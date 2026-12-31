//! 边下边算 SHA-256（ring 硬件加速）+ 整文件快速哈希 + 结果缓存。
//!
//! 背景：替代 lib.rs 里自写的标量 SHA-256。ring 在支持的 CPU 上走
//! SHA-NI / ARMv8 crypto 指令，速度通常是标量实现的数倍。
//! 接入前提：Cargo.toml 增加直接依赖 `ring = "0.17"`
//! （rustls 的 ring feature 已间接引入同一版本，不增加新代码体积大头）。
//!
//! 三件套：
//! - [`StreamHasher`]：下载分段乱序到达时按顺序水位线喂哈希，
//!   下完即得结果，不必再把整个文件读一遍。
//! - [`sha256_file_fast`]：下完后算 / 手动算时的大缓冲整文件哈希，带进度回调。
//! - [`HashCache`]：纯内存结果缓存，文件指纹（大小+修改时间）没变就不重算。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ring::digest::{Context, SHA256};

/// pending（已到达但水位线还没轮到）缓存的字节上限：64 MiB。
/// 超过说明段到达顺序太乱（或有段长期缺失），调用方应放弃流式哈希，
/// 下完后用 [`sha256_file_fast`] 兜底，而不是让内存无限涨。
pub const PENDING_CAP_BYTES: u64 = 64 * 1024 * 1024;

/// [`HashCache`] 默认容量（条）。
pub const HASH_CACHE_CAPACITY: usize = 256;

/// [`sha256_file_fast`] 的读缓冲：1 MiB。
pub const FILE_BUF_BYTES: usize = 1024 * 1024;

/// [`sha256_file_fast`] 进度回调步长：每推进 16 MiB 回调一次（外加结尾一次）。
pub const PROGRESS_STEP_BYTES: u64 = 16 * 1024 * 1024;

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

/// 一次性算一段内存数据的 SHA-256 十六进制（小写）。
/// 给已有完整字节的场景用（分段校验、测试对照等）。
pub fn sha256_hex_fast(data: &[u8]) -> String {
    hex_lower(ring::digest::digest(&SHA256, data).as_ref())
}

/// [`StreamHasher::feed`] 的失败原因。
///
/// 任何一种 Err 都保证哈希器状态未被这次 feed 修改：
/// 调用方可以放弃流式（推荐，pending 超限时），也可以修正后重试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamHashError {
    /// pending 总字节将超过上限。调用方应放弃流式哈希、下完后整文件算。
    PendingOverflow {
        /// 当前已缓存的 pending 字节数。
        pending_bytes: u64,
        /// 这次 feed 新增加（去重后）的 pending 字节数。
        attempted_add: u64,
        /// pending 上限。
        cap: u64,
    },
    /// 数据区间超出预期总长（多半是总长变了或段偏移算错）。
    BeyondExpected {
        offset: u64,
        end: u64,
        expected_total: u64,
    },
    /// offset + data.len() 溢出 u64。
    OffsetOverflow { offset: u64, len: u64 },
}

impl fmt::Display for StreamHashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamHashError::PendingOverflow {
                pending_bytes,
                attempted_add,
                cap,
            } => write!(
                f,
                "流式哈希 pending 超限：已缓存 {pending_bytes} 字节，再加 {attempted_add} 超过上限 {cap}"
            ),
            StreamHashError::BeyondExpected {
                offset,
                end,
                expected_total,
            } => write!(
                f,
                "流式哈希数据越界：区间 [{offset}, {end}) 超出预期总长 {expected_total}"
            ),
            StreamHashError::OffsetOverflow { offset, len } => {
                write!(f, "流式哈希偏移溢出：offset {offset} + len {len}")
            }
        }
    }
}

impl std::error::Error for StreamHashError {}

/// 顺序水位线流式哈希器：分段乱序到达也能边下边算。
///
/// 原理：哈希只能按文件顺序喂。维护一条水位线 `watermark`——
/// `[0, watermark)` 已喂入哈希；到达的段若正好接上水位线就直接喂并
/// 顺带把 pending 里接得上的段一并喂掉；接不上的先按偏移缓存进
/// `pending`，等缺口补齐再喂。下完时水位线 == 总长即得结果，
/// 省掉下完后整文件重读一遍。
///
/// 容忍重叠/重复字节（尾部抢占、段拆分会重复写同一区间）：
/// - 落在水位线以下的部分直接截掉，只喂新部分；
/// - 与 pending 已缓存区间重叠的部分去重，只缓存没见过的子区间；
/// - 同一区间重复 feed 不会重复喂哈希。
/// 前提：同一区间每次给的字节一致（同一文件的同一位置，本就该一致）。
///
/// pending 总字节封顶 [`PENDING_CAP_BYTES`]（64 MiB），超限返回
/// [`StreamHashError::PendingOverflow`] 且状态不变，调用方放弃流式、
/// 下完后用 [`sha256_file_fast`] 兜底。
pub struct StreamHasher {
    ctx: Context,
    watermark: u64,
    pending: BTreeMap<u64, Vec<u8>>,
    pending_bytes: u64,
    expected_total: u64,
    pending_cap: u64,
}

impl StreamHasher {
    /// 新建，预期文件总长 `expected_total` 字节，pending 上限 64 MiB。
    pub fn new(expected_total: u64) -> Self {
        Self::with_pending_cap(expected_total, PENDING_CAP_BYTES)
    }

    /// 新建并指定 pending 上限（测试或内存紧张场景用）。
    pub fn with_pending_cap(expected_total: u64, pending_cap: u64) -> Self {
        StreamHasher {
            ctx: Context::new(&SHA256),
            watermark: 0,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            expected_total,
            pending_cap,
        }
    }

    /// 后补预期总长（下载开始时总长未知、先按 u64::MAX 喂，探测到总长再钉死）。
    pub fn set_expected_total(&mut self, total: u64) {
        self.expected_total = total;
    }

    /// 预期总长。
    pub fn expected_total(&self) -> u64 {
        self.expected_total
    }

    /// 水位线：`[0, watermark)` 已按顺序喂入哈希。
    pub fn watermark(&self) -> u64 {
        self.watermark
    }

    /// pending 里缓存着的字节数（已到达、水位线还没轮到）。
    pub fn pending_bytes(&self) -> u64 {
        self.pending_bytes
    }

    /// 是否已全部喂完（水位线 == 预期总长）。
    pub fn is_complete(&self) -> bool {
        self.watermark == self.expected_total
    }

    /// 喂一段数据：`data` 是文件区间 `[offset, offset + data.len())` 的字节。
    ///
    /// 乱序、重叠、重复都可（见结构体文档）。空 `data` 是无操作。
    /// 区间超出预期总长或 pending 将超限时返回 Err 且状态不变。
    pub fn feed(&mut self, offset: u64, data: &[u8]) -> Result<(), StreamHashError> {
        if data.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(StreamHashError::OffsetOverflow {
                offset,
                len: data.len() as u64,
            })?;
        if end > self.expected_total {
            return Err(StreamHashError::BeyondExpected {
                offset,
                end,
                expected_total: self.expected_total,
            });
        }

        let mut off = offset;
        let mut rest = data;
        loop {
            // 截掉水位线以下（已喂过）的重复部分。
            if off < self.watermark {
                let skip = (self.watermark - off) as usize;
                if skip >= rest.len() {
                    return Ok(()); // 整段都是重复字节
                }
                rest = &rest[skip..];
                off = self.watermark;
            }
            if rest.is_empty() {
                return Ok(());
            }

            if off == self.watermark {
                // 接得上水位线：直接喂，但最多喂到 pending 第一段的起点，
                // 再往后与 pending 重叠的部分交给下一轮去重/排空处理，
                // 这样大段顺序数据不占 pending 额度。
                let next_pending = self
                    .pending
                    .keys()
                    .next()
                    .copied()
                    .unwrap_or(u64::MAX);
                // 不变量：pending 段起点 > watermark（排空时维护），
                // 所以 next_pending > off，下面的减法不会下溢。
                let room = next_pending.saturating_sub(off);
                let take = (rest.len() as u64).min(room) as usize;
                if take > 0 {
                    self.ctx.update(&rest[..take]);
                    self.watermark += take as u64;
                    off += take as u64;
                    rest = &rest[take..];
                }
                self.drain_pending();
                // rest 可能已被水位线追上（与刚排空的 pending 重叠），
                // 回到循环头截断/继续喂。
                continue;
            }

            // off > watermark：前面有缺口，整段进 pending（内部去重合并）。
            return self.insert_pending(off, rest);
        }
    }

    /// 把 `[off, off + rest.len())` 中尚未缓存的子区间存入 pending。
    /// 调用前保证 off > watermark。超限返回 Err 且不修改状态。
    fn insert_pending(&mut self, off: u64, rest: &[u8]) -> Result<(), StreamHashError> {
        let end = off + rest.len() as u64;

        // 先算未被已有 pending 区间覆盖的子区间（去重）。
        let mut uncovered: Vec<(u64, u64)> = Vec::new();
        let mut cursor = off;
        // 左邻居可能部分覆盖开头。
        if let Some((&s, v)) = self.pending.range(..=off).next_back() {
            let e = s + v.len() as u64;
            if e > cursor {
                cursor = e.min(end);
            }
        }
        for (&s, v) in self.pending.range(off..end) {
            if s > cursor {
                uncovered.push((cursor, s.min(end)));
            }
            let e = s + v.len() as u64;
            if e > cursor {
                cursor = e.min(end);
            }
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            uncovered.push((cursor, end));
        }

        let add: u64 = uncovered.iter().map(|(s, e)| e - s).sum();
        if add == 0 {
            return Ok(()); // 整段已被 pending 覆盖，重复字节
        }
        if self.pending_bytes + add > self.pending_cap {
            return Err(StreamHashError::PendingOverflow {
                pending_bytes: self.pending_bytes,
                attempted_add: add,
                cap: self.pending_cap,
            });
        }

        // 逐个子区间插入，与左右相邻段合并，避免碎片化。
        for (s, e) in uncovered {
            let chunk = &rest[(s - off) as usize..(e - off) as usize];
            let right = self.pending.remove(&e); // 右邻居：起点正好是 e
            let left_key = self
                .pending
                .range(..s)
                .next_back()
                .filter(|(&ls, lv)| ls + lv.len() as u64 == s)
                .map(|(&ls, _)| ls);
            match (left_key, right) {
                (Some(ls), Some(rv)) => {
                    // 左右都接上：三段并成一段。
                    let lv = self.pending.remove(&ls).expect("left neighbor exists");
                    let mut merged = Vec::with_capacity(lv.len() + chunk.len() + rv.len());
                    merged.extend_from_slice(&lv);
                    merged.extend_from_slice(chunk);
                    merged.extend_from_slice(&rv);
                    self.pending.insert(ls, merged);
                }
                (Some(ls), None) => {
                    self.pending
                        .get_mut(&ls)
                        .expect("left neighbor exists")
                        .extend_from_slice(chunk);
                }
                (None, Some(rv)) => {
                    let mut merged = Vec::with_capacity(chunk.len() + rv.len());
                    merged.extend_from_slice(chunk);
                    merged.extend_from_slice(&rv);
                    self.pending.insert(s, merged);
                }
                (None, None) => {
                    self.pending.insert(s, chunk.to_vec());
                }
            }
        }
        self.pending_bytes += add;
        Ok(())
    }

    /// 把 pending 里接得上水位线的段依次喂入哈希。
    fn drain_pending(&mut self) {
        loop {
            let Some((&s, v)) = self.pending.iter().next() else {
                return;
            };
            let e = s + v.len() as u64;
            if s > self.watermark {
                return; // 还有缺口
            }
            let (_, v) = self.pending.pop_first().expect("first entry exists");
            self.pending_bytes -= v.len() as u64;
            if e <= self.watermark {
                continue; // 整段已在水位线以下（防御性，正常不发生）
            }
            // s <= watermark < e：只喂水位线之后的部分（防御性截断）。
            let skip = (self.watermark - s) as usize;
            self.ctx.update(&v[skip..]);
            self.watermark = e;
        }
    }

    /// 取最终哈希（小写十六进制）。
    ///
    /// 仅当水位线 == 预期总长（全部字节已按序喂完）时返回 `Some`；
    /// 有缺口返回 `None`，调用方应回退整文件算。
    /// 不消费 self（克隆上下文结算），缺口补齐后可再取。
    pub fn finish_hex(&self) -> Option<String> {
        if self.watermark != self.expected_total {
            return None;
        }
        Some(hex_lower(self.ctx.clone().finish().as_ref()))
    }
}

/// 整文件 SHA-256（小写十六进制）：1 MiB 大缓冲顺序读，ring 硬件加速。
///
/// `progress(done, total)` 每推进 16 MiB 回调一次，读完再回调一次
/// `(实际读到的字节数, total)`（与上一次相同则不重复回调；
/// 空文件回调一次 `(0, 0)`）。`total` 取打开文件时的元数据大小，
/// 文件在读的过程中被改动时 done 可能与 total 不一致，以返回值为准。
pub fn sha256_file_fast(
    path: &Path,
    mut progress: impl FnMut(u64, u64),
) -> io::Result<String> {
    let mut file = File::open(path)?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut ctx = Context::new(&SHA256);
    let mut buf = vec![0u8; FILE_BUF_BYTES];
    let mut done: u64 = 0;
    let mut last_reported: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
        done += n as u64;
        if done - last_reported >= PROGRESS_STEP_BYTES {
            progress(done, total);
            last_reported = done;
        }
    }
    if done != last_reported || done == 0 {
        progress(done, total);
    }
    Ok(hex_lower(ctx.finish().as_ref()))
}

/// 文件指纹：(大小, 修改时间秒)。修改时间取不到时记 0。
/// 秒级粒度：同一秒内同大小改内容指纹不变——缓存据此命中是已知取舍，
/// 校验场景下文件下完后不再被写，可接受。
fn file_fingerprint(path: &Path) -> io::Result<(u64, i64)> {
    let meta = std::fs::metadata(path)?;
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).ok(),
            Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
        })
        .unwrap_or(0);
    Ok((meta.len(), mtime_secs))
}

struct CacheEntry {
    size: u64,
    mtime_secs: i64,
    hex: String,
    checked_at: u64, // 校验完成时刻，Unix 秒
}

/// SHA-256 结果缓存（纯内存，不落盘）。
///
/// key 是文件路径，条目存指纹 `(size, mtime_secs)` 与 `(hex, checked_at)`。
/// [`HashCache::get`] 命中且当前文件指纹未变才返回 hex，指纹变了
/// （或文件没了）就删条目返回 `None`，调用方重算后 [`HashCache::put`]。
/// 容量封顶 [`HASH_CACHE_CAPACITY`]（256）条，超了淘汰最旧的
/// （put 更新已有条目会刷新它的新旧顺序）。
pub struct HashCache {
    map: HashMap<PathBuf, CacheEntry>,
    order: VecDeque<PathBuf>, // 队首最旧；与 map 同步增删
    capacity: usize,
}

impl Default for HashCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HashCache {
    /// 新建，容量 256 条。
    pub fn new() -> Self {
        Self::with_capacity(HASH_CACHE_CAPACITY)
    }

    /// 新建并指定容量（至少 1）。
    pub fn with_capacity(capacity: usize) -> Self {
        HashCache {
            map: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    /// 条目数。
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 清空。
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    /// 查缓存：读当前文件指纹，与条目指纹一致才返回 hex；
    /// 指纹变了/文件不存在则删条目并返回 `None`。
    pub fn get(&mut self, path: &Path) -> Option<String> {
        let (size, mtime_secs) = match file_fingerprint(path) {
            Ok(fp) => fp,
            Err(_) => {
                self.remove(path);
                return None;
            }
        };
        self.get_fingerprint(path, size, mtime_secs)
    }

    /// 同 [`HashCache::get`]，但指纹由调用方给出（已有元数据时免一次 stat，
    /// 也方便测试）。指纹不一致删条目返回 `None`。
    pub fn get_fingerprint(
        &mut self,
        path: &Path,
        size: u64,
        mtime_secs: i64,
    ) -> Option<String> {
        match self.map.get(path) {
            Some(e) if e.size == size && e.mtime_secs == mtime_secs => Some(e.hex.clone()),
            Some(_) => {
                self.remove(path);
                None
            }
            None => None,
        }
    }

    /// 连同校验时刻一起查：返回 `(hex, checked_at_unix_secs)`。
    /// 指纹校验规则同 [`HashCache::get`]。
    pub fn get_entry(&mut self, path: &Path) -> Option<(String, u64)> {
        let (size, mtime_secs) = match file_fingerprint(path) {
            Ok(fp) => fp,
            Err(_) => {
                self.remove(path);
                return None;
            }
        };
        match self.map.get(path) {
            Some(e) if e.size == size && e.mtime_secs == mtime_secs => {
                Some((e.hex.clone(), e.checked_at))
            }
            Some(_) => {
                self.remove(path);
                None
            }
            None => None,
        }
    }

    /// 存结果：指纹取当前文件状态。文件 stat 失败返回 Err 且不存。
    pub fn put(&mut self, path: &Path, hex: impl Into<String>) -> io::Result<()> {
        let (size, mtime_secs) = file_fingerprint(path)?;
        self.put_fingerprint(path, size, mtime_secs, hex);
        Ok(())
    }

    /// 存结果，指纹由调用方给出。已有条目则覆盖并刷新新旧顺序；
    /// 超过容量淘汰最旧的。
    pub fn put_fingerprint(
        &mut self,
        path: &Path,
        size: u64,
        mtime_secs: i64,
        hex: impl Into<String>,
    ) {
        let checked_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let key = path.to_path_buf();
        if self.map.contains_key(&key) {
            self.order.retain(|p| p != &key);
        }
        self.order.push_back(key.clone());
        self.map.insert(
            key,
            CacheEntry {
                size,
                mtime_secs,
                hex: hex.into(),
                checked_at,
            },
        );
        while self.map.len() > self.capacity {
            match self.order.pop_front() {
                Some(oldest) => {
                    self.map.remove(&oldest);
                }
                None => break,
            }
        }
    }

    /// 删一条（不存在也无妨）。
    pub fn remove(&mut self, path: &Path) {
        if self.map.remove(path).is_some() {
            self.order.retain(|p| p != path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 确定性伪随机数据（xorshift），免引 rand。
    fn sample_data(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 32) as u8
            })
            .collect()
    }

    fn temp_file(name: &str, data: &[u8]) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "blankdown-hash-stream-{}-{name}",
            std::process::id()
        ));
        std::fs::write(&p, data).unwrap();
        p
    }

    #[test]
    fn known_vector_in_order() {
        let mut h = StreamHasher::new(3);
        h.feed(0, b"abc").unwrap();
        assert_eq!(h.watermark(), 3);
        assert!(h.is_complete());
        assert_eq!(
            h.finish_hex().as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        // 空文件
        let h0 = StreamHasher::new(0);
        assert_eq!(
            h0.finish_hex().as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }

    #[test]
    fn out_of_order_matches_whole() {
        let data = sample_data(1_000_003, 0x1234_5678);
        // 切成不等长段，逆序 + 奇偶交错两种乱序各喂一遍。
        let mut chunks: Vec<(u64, &[u8])> = Vec::new();
        let mut off = 0usize;
        let mut size = 1usize;
        while off < data.len() {
            let end = (off + size).min(data.len());
            chunks.push((off as u64, &data[off..end]));
            off = end;
            size = size * 2 + 7;
            if size > 100_000 {
                size = 999;
            }
        }
        let expected = sha256_hex_fast(&data);

        let mut h = StreamHasher::new(data.len() as u64);
        for (o, c) in chunks.iter().rev() {
            h.feed(*o, c).unwrap();
        }
        assert_eq!(h.watermark(), data.len() as u64);
        assert_eq!(h.pending_bytes(), 0);
        assert_eq!(h.finish_hex().as_deref(), Some(expected.as_str()));

        let mut h2 = StreamHasher::new(data.len() as u64);
        for (o, c) in chunks.iter().skip(1).step_by(2).chain(chunks.iter().step_by(2)) {
            h2.feed(*o, c).unwrap();
        }
        assert_eq!(h2.finish_hex().as_deref(), Some(expected.as_str()));

        // 与整文件哈希一致
        let f = temp_file("whole.bin", &data);
        let mut last = (0u64, 0u64);
        let hex = sha256_file_fast(&f, |done, total| last = (done, total)).unwrap();
        assert_eq!(hex, expected);
        assert_eq!(last, (data.len() as u64, data.len() as u64));
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn gap_finish_is_none() {
        let data = sample_data(100, 42);
        let mut h = StreamHasher::new(100);
        h.feed(0, &data[..40]).unwrap();
        h.feed(60, &data[60..]).unwrap(); // 缺 [40, 60)
        assert_eq!(h.watermark(), 40);
        assert_eq!(h.pending_bytes(), 40);
        assert_eq!(h.finish_hex(), None);
        // 补齐缺口后可取（finish 不消费状态）
        h.feed(40, &data[40..60]).unwrap();
        assert_eq!(h.finish_hex().as_deref(), Some(sha256_hex_fast(&data).as_str()));
    }

    #[test]
    fn pending_overflow_err_and_state_unchanged() {
        assert_eq!(PENDING_CAP_BYTES, 64 * 1024 * 1024);
        let data = sample_data(1000, 7);
        // 小上限走同一代码路径，免得测试真分配 64 MiB。
        let mut h = StreamHasher::with_pending_cap(1000, 100);
        h.feed(500, &data[500..600]).unwrap(); // pending 100，正好到顶
        let err = h.feed(700, &data[700..701]).unwrap_err();
        assert!(matches!(
            err,
            StreamHashError::PendingOverflow {
                pending_bytes: 100,
                attempted_add: 1,
                cap: 100
            }
        ));
        // 状态不变：水位线/pending 原样，之后顺序喂仍能完成。
        assert_eq!(h.watermark(), 0);
        assert_eq!(h.pending_bytes(), 100);
        h.feed(0, &data[..500]).unwrap(); // 接上并排空 pending 的 [500,600)
        assert_eq!(h.watermark(), 600);
        h.feed(600, &data[600..]).unwrap();
        assert_eq!(h.finish_hex().as_deref(), Some(sha256_hex_fast(&data).as_str()));

        // 顺序大段不占 pending 额度：上限 10 也能喂 1000 字节顺序数据。
        let mut h2 = StreamHasher::with_pending_cap(1000, 10);
        h2.feed(0, &data).unwrap();
        assert_eq!(h2.finish_hex().as_deref(), Some(sha256_hex_fast(&data).as_str()));
    }

    #[test]
    fn overlapping_and_duplicate_feeds_dedup() {
        let data = sample_data(400, 99);
        let expected = sha256_hex_fast(&data);
        let mut h = StreamHasher::new(400);

        // 先到后段，再喂与 pending 重叠的段（重叠部分去重，只补新子区间）。
        h.feed(200, &data[200..300]).unwrap();
        h.feed(150, &data[150..250]).unwrap(); // [200,250) 与 pending 重叠
        assert_eq!(h.watermark(), 0);
        assert_eq!(h.pending_bytes(), 150); // [150,300)，不是 200

        // 整段落在 pending 内：纯重复，无操作。
        h.feed(180, &data[180..220]).unwrap();
        assert_eq!(h.pending_bytes(), 150);

        // 喂接水位线的段且尾巴与 pending 重叠：喂到 150 后排空到 300，
        // 重叠的 [150,180) 截掉不重复喂。
        h.feed(0, &data[..180]).unwrap();
        assert_eq!(h.watermark(), 300);
        assert_eq!(h.pending_bytes(), 0);

        // 整段在水位线以下：纯重复。
        h.feed(50, &data[50..120]).unwrap();
        assert_eq!(h.watermark(), 300);

        // 跨水位线重叠：[250,400) 只喂 [300,400)。
        h.feed(250, &data[250..400]).unwrap();
        assert_eq!(h.watermark(), 400);
        assert_eq!(h.finish_hex().as_deref(), Some(expected.as_str()));

        // 尾部抢占式重复：同一区间喂两遍 + 段拆分重叠。
        let mut h2 = StreamHasher::new(400);
        h2.feed(300, &data[300..400]).unwrap();
        h2.feed(300, &data[300..400]).unwrap(); // 精确重复
        h2.feed(0, &data[..350]).unwrap(); // 覆盖 pending 头部
        assert_eq!(h2.watermark(), 400);
        assert_eq!(h2.finish_hex().as_deref(), Some(expected.as_str()));
    }

    #[test]
    fn beyond_expected_err() {
        let mut h = StreamHasher::new(10);
        let err = h.feed(5, &[0u8; 6]).unwrap_err();
        assert!(matches!(
            err,
            StreamHashError::BeyondExpected {
                offset: 5,
                end: 11,
                expected_total: 10
            }
        ));
        assert_eq!(h.watermark(), 0);
        h.feed(0, &[0u8; 10]).unwrap();
        assert!(h.is_complete());
        // 空 feed 无操作，哪怕偏移在末尾。
        h.feed(10, &[]).unwrap();
    }

    #[test]
    fn sha256_file_fast_progress_and_empty() {
        let f = temp_file("abc.bin", b"abc");
        let mut calls = Vec::new();
        let hex = sha256_file_fast(&f, |d, t| calls.push((d, t))).unwrap();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(calls, vec![(3, 3)]);
        let _ = std::fs::remove_file(&f);

        let f0 = temp_file("empty.bin", b"");
        let mut calls0 = Vec::new();
        let hex0 = sha256_file_fast(&f0, |d, t| calls0.push((d, t))).unwrap();
        assert_eq!(
            hex0,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(calls0, vec![(0, 0)]);
        let _ = std::fs::remove_file(&f0);
    }

    #[test]
    fn cache_fingerprint_change_invalidates() {
        let mut cache = HashCache::new();
        let p = Path::new("/tmp/whatever.bin");
        cache.put_fingerprint(p, 100, 1_700_000_000, "aa".repeat(32));
        assert_eq!(cache.get_fingerprint(p, 100, 1_700_000_000), Some("aa".repeat(32)));
        // 大小变了 → 失效并删条目
        assert_eq!(cache.get_fingerprint(p, 101, 1_700_000_000), None);
        assert!(cache.is_empty());
        // 修改时间变了 → 失效
        cache.put_fingerprint(p, 100, 1_700_000_000, "bb".repeat(32));
        assert_eq!(cache.get_fingerprint(p, 100, 1_700_000_001), None);
        assert!(cache.is_empty());

        // 真文件路径：put/get 命中，文件变大后失效，文件删掉后失效。
        let f = temp_file("cache.bin", b"hello");
        cache.put(&f, "cc".repeat(32)).unwrap();
        assert_eq!(cache.get(&f), Some("cc".repeat(32)));
        let (hex, checked_at) = cache.get_entry(&f).unwrap();
        assert_eq!(hex, "cc".repeat(32));
        assert!(checked_at > 0);
        std::fs::write(&f, b"hello world").unwrap();
        assert_eq!(cache.get(&f), None);
        cache.put(&f, "dd".repeat(32)).unwrap();
        let _ = std::fs::remove_file(&f);
        assert_eq!(cache.get(&f), None);
    }

    #[test]
    fn cache_evicts_oldest_and_update_refreshes() {
        assert_eq!(HASH_CACHE_CAPACITY, 256);
        let mut cache = HashCache::with_capacity(3);
        for i in 0..4 {
            cache.put_fingerprint(
                Path::new(&format!("/tmp/f{i}.bin")),
                1,
                1,
                format!("{i:064x}"),
            );
        }
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get_fingerprint(Path::new("/tmp/f0.bin"), 1, 1), None);
        assert!(cache.get_fingerprint(Path::new("/tmp/f3.bin"), 1, 1).is_some());

        // 更新已有条目刷新新旧：f1 更新后，再加一条淘汰的是 f2 而不是 f1。
        cache.put_fingerprint(Path::new("/tmp/f1.bin"), 2, 2, "ff".repeat(32));
        cache.put_fingerprint(Path::new("/tmp/f4.bin"), 1, 1, "ee".repeat(32));
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get_fingerprint(Path::new("/tmp/f2.bin"), 1, 1), None);
        assert_eq!(
            cache.get_fingerprint(Path::new("/tmp/f1.bin"), 2, 2),
            Some("ff".repeat(32))
        );
    }
}
