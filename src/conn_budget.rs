//! 全局连接总预算：所有下载任务共用一个连接数上限，防止多任务叠加
//! 把连接数撑爆（路由器/运营商 NAT/服务器限流都先死在这上面）。
//!
//! 用法：每条真实连接（HTTP 分段、种子 peer 等）建立前先
//! [`ConnBudget::try_acquire`] 或 [`ConnBudget::acquire_blocking`] 拿到
//! 一个 guard，连接结束时 guard 被 drop 自动释放名额。guard 活着多久，
//! 名额就占多久，不要提前 drop 也不要忘记 drop。
//!
//! 纯逻辑模块：只用标准库原子量，不依赖下载器其他代码，可单独
//! `rustc --edition 2021 --test conn_budget.rs` 自测。

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// 全局连接上限的最小值：再小多任务就基本跑不动了。
pub const MIN_LIMIT: usize = 8;
/// 全局连接上限的最大值：再大对家用网络只有害处。
pub const MAX_LIMIT: usize = 512;
/// 未配置时的默认全局连接上限。
pub const DEFAULT_LIMIT: usize = 64;
/// 单任务连接上限的保底值：任务再多，每个任务也至少能尝试这么多条，
/// 真正的总量仍由全局预算硬卡，保底只是不让单任务被均分压到没法跑。
pub const MIN_TASK_CAP: usize = 4;
/// [`ConnBudget::acquire_blocking`] 的轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 把任意配置值钳进 `MIN_LIMIT..=MAX_LIMIT`。
const fn clamp_limit(n: usize) -> usize {
    if n < MIN_LIMIT {
        MIN_LIMIT
    } else if n > MAX_LIMIT {
        MAX_LIMIT
    } else {
        n
    }
}

/// 全局连接总预算。线程安全，可放 `static`、可包 `Arc` 跨线程共享。
///
/// `limit` 是当前总上限（运行时可改），`active` 是已被 guard 占住的
/// 名额数。改小上限不会踢掉已有连接，只是新连接要等 `active` 降到
/// 新上限以下才能进来。
pub struct ConnBudget {
    limit: AtomicUsize,
    active: AtomicUsize,
}

impl ConnBudget {
    /// 新建预算，`limit` 会被钳进 `8..=512`。`const fn`，可直接做静态量：
    /// `static BUDGET: ConnBudget = ConnBudget::new(128);`
    pub const fn new(limit: usize) -> Self {
        Self {
            limit: AtomicUsize::new(clamp_limit(limit)),
            active: AtomicUsize::new(0),
        }
    }

    /// 当前总上限（已钳制过的值）。
    pub fn limit(&self) -> usize {
        self.limit.load(Ordering::Acquire)
    }

    /// 当前已被占住的名额数（活着的 guard 数）。
    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    /// 当前还能立刻抢到的名额数；上限被调到 `active` 以下时为 0。
    pub fn available(&self) -> usize {
        self.limit().saturating_sub(self.active())
    }

    /// 运行时改总上限，`n` 钳进 `8..=512`，返回实际生效值。
    /// 调大立刻放行等待者（阻塞等待者最迟一个轮询周期内抢到）；
    /// 调小不影响已有 guard，只拦新连接。
    pub fn set_limit(&self, n: usize) -> usize {
        let clamped = clamp_limit(n);
        self.limit.store(clamped, Ordering::Release);
        clamped
    }

    /// 非阻塞抢一个名额：`active < limit` 才成功，满了立刻返回 `None`。
    ///
    /// CAS 循环保证并发抢占下成功数永不超过当时的 `limit`
    /// （`set_limit` 调小的瞬间，已在 CAS 路上的抢占可能按旧上限成功，
    /// 这是可接受的：已有连接本来就不踢）。
    pub fn try_acquire(&self) -> Option<ConnGuard<'_>> {
        let mut cur = self.active.load(Ordering::Acquire);
        loop {
            if cur >= self.limit() {
                return None;
            }
            match self.active.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(ConnGuard { budget: self }),
                Err(actual) => cur = actual,
            }
        }
    }

    /// 阻塞等一个名额：每 10ms 轮询一次。
    ///
    /// `cancel` 被置 `true` 立即返回 `None`（含一进来就已取消，哪怕
    /// 有空名额也不抢）；等满 `timeout` 仍没名额返回 `None`。
    /// `timeout` 为零时只试抢一次。等待期间 `set_limit` 调大或有
    /// guard 释放，最迟一个轮询周期内抢到。
    pub fn acquire_blocking(
        &self,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Option<ConnGuard<'_>> {
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            if let Some(guard) = self.try_acquire() {
                return Some(guard);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            thread::sleep(POLL_INTERVAL.min(deadline - now));
        }
    }

    /// [`ConnBudget::try_acquire`] 的自有版：guard 自己持有 `Arc`，
    /// 可 move 进 spawn 出去的下载线程，不受借用生命周期限制。
    pub fn try_acquire_owned(self: &Arc<Self>) -> Option<ConnGuardOwned> {
        self.try_acquire()
            .map(|guard| ConnGuardOwned::from_borrowed(guard, Arc::clone(self)))
    }

    /// [`ConnBudget::acquire_blocking`] 的自有版，语义同上。
    pub fn acquire_blocking_owned(
        self: &Arc<Self>,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Option<ConnGuardOwned> {
        self.acquire_blocking(cancel, timeout)
            .map(|guard| ConnGuardOwned::from_borrowed(guard, Arc::clone(self)))
    }
}

impl Default for ConnBudget {
    fn default() -> Self {
        Self::new(DEFAULT_LIMIT)
    }
}

impl fmt::Debug for ConnBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnBudget")
            .field("limit", &self.limit())
            .field("active", &self.active())
            .finish()
    }
}

/// 一个已占住的连接名额（借用版）。drop 时自动释放。
#[must_use = "guard 被 drop 就立刻释放名额，拿到后要持有到连接结束"]
pub struct ConnGuard<'a> {
    budget: &'a ConnBudget,
}

impl fmt::Debug for ConnGuard<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnGuard")
            .field("active", &self.budget.active())
            .field("limit", &self.budget.limit())
            .finish()
    }
}

impl Drop for ConnGuard<'_> {
    fn drop(&mut self) {
        // 名额只由 guard 增减，active 不会下溢；fetch_sub 返回旧值无需处理。
        self.budget.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 一个已占住的连接名额（自有版，持有 `Arc<ConnBudget>`）。
/// drop 时自动释放，可跨线程 move。
#[must_use = "guard 被 drop 就立刻释放名额，拿到后要持有到连接结束"]
pub struct ConnGuardOwned {
    budget: Arc<ConnBudget>,
}

impl ConnGuardOwned {
    /// 把借用版 guard 转成自有版：名额数不变，只是所有权从借用换成 Arc。
    /// `forget` 掉借用版防止它 drop 时误减一次。
    fn from_borrowed(guard: ConnGuard<'_>, budget: Arc<ConnBudget>) -> Self {
        debug_assert!(std::ptr::eq(guard.budget, &*budget));
        std::mem::forget(guard);
        Self { budget }
    }
}

impl fmt::Debug for ConnGuardOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnGuardOwned")
            .field("active", &self.budget.active())
            .field("limit", &self.budget.limit())
            .finish()
    }
}

impl Drop for ConnGuardOwned {
    fn drop(&mut self) {
        self.budget.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 单任务连接上限与全局预算的协调（纯函数）。
///
/// 规则：全局上限按活跃任务数均分，保底 [`MIN_TASK_CAP`]（4），
/// 封顶该任务自己的线程数配置 `task_threads`，且永不超过全局上限本身。
///
/// - `active_tasks` 为 0 按 1 算（没有活跃任务时问上限，按独占算）。
/// - `task_threads` 为 0 返回 0（任务自己不许开连接，保底也不越过它）。
/// - `global_limit` 小于保底值时以全局为准（如全局 2 返回至多 2），
///   保底是防均分压太狠，不是用来突破全局总量的。
///
/// 注意保底意味着各任务上限之和可以超过全局上限，最终总量由
/// [`ConnBudget`] 硬卡，超出的连接在 `acquire_blocking` 里等名额。
pub fn effective_task_cap(global_limit: usize, active_tasks: usize, task_threads: usize) -> usize {
    let share = global_limit / active_tasks.max(1);
    share
        .max(MIN_TASK_CAP)
        .min(task_threads)
        .min(global_limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::sync::Barrier;

    fn fill(budget: &ConnBudget, n: usize) -> Vec<ConnGuard<'_>> {
        (0..n)
            .map(|_| budget.try_acquire().expect("填名额时不应失败"))
            .collect()
    }

    #[test]
    fn new_clamps_limit() {
        assert_eq!(ConnBudget::new(0).limit(), MIN_LIMIT);
        assert_eq!(ConnBudget::new(1).limit(), MIN_LIMIT);
        assert_eq!(ConnBudget::new(8).limit(), 8);
        assert_eq!(ConnBudget::new(128).limit(), 128);
        assert_eq!(ConnBudget::new(512).limit(), MAX_LIMIT);
        assert_eq!(ConnBudget::new(usize::MAX).limit(), MAX_LIMIT);
        assert_eq!(ConnBudget::default().limit(), DEFAULT_LIMIT);
        assert_eq!(ConnBudget::new(64).active(), 0);
        assert_eq!(ConnBudget::new(64).available(), 64);
    }

    #[test]
    fn acquire_until_full_then_release_and_reacquire() {
        let budget = ConnBudget::new(8);
        let mut guards = fill(&budget, 8);
        assert_eq!(budget.active(), 8);
        assert_eq!(budget.available(), 0);
        assert!(budget.try_acquire().is_none(), "满了不该再抢到");

        guards.pop(); // 释放一个
        assert_eq!(budget.active(), 7);
        let again = budget.try_acquire().expect("释放后应能再抢");
        assert_eq!(budget.active(), 8);
        assert!(budget.try_acquire().is_none());

        drop(again);
        drop(guards);
        assert_eq!(budget.active(), 0, "全部 drop 后名额应归零");
    }

    #[test]
    fn concurrent_try_acquire_never_exceeds_limit() {
        const LIMIT: usize = 8;
        const THREADS: usize = 32;
        let budget = Arc::new(ConnBudget::new(LIMIT));
        // 所有线程抢完后在 barrier 处持有 guard 等主线程点数，
        // 保证点数时成功者都还占着名额。
        let barrier = Arc::new(Barrier::new(THREADS + 1));
        let (tx, rx) = mpsc::channel::<bool>();

        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let budget = Arc::clone(&budget);
                let barrier = Arc::clone(&barrier);
                let tx = tx.clone();
                thread::spawn(move || {
                    let guard = budget.try_acquire_owned();
                    tx.send(guard.is_some()).unwrap();
                    drop(tx); // 先放发送端，主线程的 rx.iter() 才能收尾
                    barrier.wait();
                    drop(guard);
                })
            })
            .collect();
        drop(tx);

        let successes = rx.iter().filter(|ok| *ok).count();
        assert_eq!(successes, LIMIT, "32 线程抢 8 个名额应恰好成功 8 个");
        assert_eq!(budget.active(), LIMIT);

        barrier.wait(); // 放行所有线程 drop guard
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(budget.active(), 0);
    }

    #[test]
    fn acquire_blocking_times_out_when_full() {
        let budget = ConnBudget::new(8);
        let _guards = fill(&budget, 8);
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        let got = budget.acquire_blocking(&cancel, Duration::from_millis(80));
        let elapsed = start.elapsed();
        assert!(got.is_none());
        assert!(elapsed >= Duration::from_millis(70), "应等满超时: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "超时后不应久等: {elapsed:?}");
    }

    #[test]
    fn acquire_blocking_zero_timeout_tries_once() {
        let budget = ConnBudget::new(8);
        let cancel = AtomicBool::new(false);
        let guard = budget.acquire_blocking(&cancel, Duration::ZERO);
        assert!(guard.is_some(), "有空名额时零超时也应抢到");
        drop(guard);

        let _guards = fill(&budget, 8);
        assert!(budget
            .acquire_blocking(&cancel, Duration::ZERO)
            .is_none());
    }

    #[test]
    fn acquire_blocking_cancel_returns_immediately() {
        // 一进来就已取消：哪怕有空名额也不抢，立即返回。
        let budget = ConnBudget::new(8);
        let cancel = AtomicBool::new(true);
        let start = Instant::now();
        assert!(budget
            .acquire_blocking(&cancel, Duration::from_secs(30))
            .is_none());
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(budget.active(), 0, "取消时不应占名额");
    }

    #[test]
    fn acquire_blocking_cancel_mid_wait() {
        let budget = Arc::new(ConnBudget::new(8));
        let _guards = fill(&budget, 8);
        let cancel = Arc::new(AtomicBool::new(false));

        let waiter = {
            let budget = Arc::clone(&budget);
            let cancel = Arc::clone(&cancel);
            thread::spawn(move || {
                let start = Instant::now();
                let got = budget.acquire_blocking_owned(&cancel, Duration::from_secs(30));
                (got.is_some(), start.elapsed())
            })
        };

        thread::sleep(Duration::from_millis(60));
        cancel.store(true, Ordering::Release);
        let (got, elapsed) = waiter.join().unwrap();
        assert!(!got, "取消后不应抢到名额");
        assert!(
            elapsed < Duration::from_secs(2),
            "取消后应在一个轮询周期量级内返回: {elapsed:?}"
        );
    }

    #[test]
    fn acquire_blocking_succeeds_after_release() {
        let budget = Arc::new(ConnBudget::new(8));
        let mut guards: Vec<_> = (0..8)
            .map(|_| budget.try_acquire_owned().unwrap())
            .collect();
        let released = guards.pop().unwrap();
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            drop(released);
        });

        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        let got = budget.acquire_blocking_owned(&cancel, Duration::from_secs(5));
        assert!(got.is_some(), "有人释放后阻塞等待应抢到");
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(budget.active(), 8);
        releaser.join().unwrap();
    }

    #[test]
    fn set_limit_takes_effect_and_clamps() {
        let budget = ConnBudget::new(8);
        let mut guards = fill(&budget, 8);
        assert!(budget.try_acquire().is_none());

        // 调大：立刻能再抢。
        assert_eq!(budget.set_limit(16), 16);
        assert_eq!(budget.limit(), 16);
        guards.extend(fill(&budget, 8));
        assert_eq!(budget.active(), 16);
        assert!(budget.try_acquire().is_none());

        // 调小到 active 以下：已有 guard 不受影响，新抢被拦，
        // 直到 active 降到新上限以下。
        assert_eq!(budget.set_limit(8), 8);
        assert_eq!(budget.available(), 0);
        assert!(budget.try_acquire().is_none());
        for _ in 0..8 {
            guards.pop();
        }
        assert_eq!(budget.active(), 8);
        assert!(budget.try_acquire().is_none(), "active == limit 时仍不能抢");
        guards.pop();
        assert!(budget.try_acquire().is_some(), "降到上限以下应能抢");

        // 钳制：过小钳到 8，过大钳到 512，返回实际生效值。
        assert_eq!(budget.set_limit(0), MIN_LIMIT);
        assert_eq!(budget.set_limit(1), MIN_LIMIT);
        assert_eq!(budget.set_limit(10_000), MAX_LIMIT);
        assert_eq!(budget.limit(), MAX_LIMIT);
    }

    #[test]
    fn owned_guard_moves_across_threads_and_releases() {
        let budget = Arc::new(ConnBudget::new(8));
        let guard = budget.try_acquire_owned().unwrap();
        assert_eq!(budget.active(), 1);
        let handle = thread::spawn(move || {
            // guard 在别的线程里活着，名额一直占着，线程结束 drop 释放。
            thread::sleep(Duration::from_millis(30));
            drop(guard);
        });
        assert_eq!(budget.active(), 1);
        handle.join().unwrap();
        assert_eq!(budget.active(), 0);
    }

    #[test]
    fn effective_task_cap_boundaries() {
        // 独占：封顶任务自己的线程数。
        assert_eq!(effective_task_cap(128, 1, 32), 32);
        assert_eq!(effective_task_cap(128, 1, 256), 128, "线程数超过全局时以全局为顶");
        // 均分：128 / 4 = 32，128 / 8 = 16。
        assert_eq!(effective_task_cap(128, 4, 32), 32);
        assert_eq!(effective_task_cap(128, 8, 32), 16);
        assert_eq!(effective_task_cap(100, 3, 64), 33, "均分向下取整");
        // 保底 4：均分压到 4 以下时抬到 4。
        assert_eq!(effective_task_cap(128, 64, 32), 4);
        assert_eq!(effective_task_cap(16, 8, 32), 4);
        assert_eq!(effective_task_cap(8, 100, 32), 4);
        // 线程数封顶优先于保底：任务只要 2 条就给 2 条。
        assert_eq!(effective_task_cap(128, 64, 2), 2);
        assert_eq!(effective_task_cap(128, 1, 0), 0, "任务线程数为 0 就不许开连接");
        // 活跃任务数为 0 按 1 算。
        assert_eq!(effective_task_cap(128, 0, 32), 32);
        // 全局本身小于保底：以全局为准，不突破总量。
        assert_eq!(effective_task_cap(2, 1, 32), 2);
        assert_eq!(effective_task_cap(0, 4, 32), 0);
        // 大全局小任务：封顶线程数。
        assert_eq!(effective_task_cap(512, 2, 16), 16);
    }
}
