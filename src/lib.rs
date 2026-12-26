//! BlankDown 留白下载器核心：直链多线程动态分段下载 + 种子/磁力下载，本地网页界面。
//! 借鉴思路（代码自写）：IDM 动态分段/剪贴板识别、aria2 断点续传、
//! Motrix 简洁界面、FDM 自动分类、qBittorrent 做种信息。
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const PORT: u16 = 17890;
const MIN_SPLIT: u64 = 1024 * 1024; // 剩余超过 1MB 才值得再切
const UA_BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const UA_ALT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0";

// ---------- 设置 ----------
fn d_threads() -> usize { 8 }
fn d_true() -> bool { true }
fn d_concurrent() -> usize { 3 }
fn d_timeout() -> u64 { 15 }
fn d_retry() -> u32 { 5 }
fn d_rename() -> String { "rename".into() }
fn d_ua() -> String { "chrome".into() }
fn d_retry_interval() -> u64 { 1 }

/// 自定义分类（参考 FluxDown 自定义分类的思路，代码自写）：
/// 名称 + 匹配扩展名 + 保存目录（相对下载目录的子文件夹名，或绝对路径）。
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Category {
    pub name: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub dir: String, // 留空 = 用分类名当子文件夹
}
pub fn default_categories() -> Vec<Category> {
    let mk = |name: &str, exts: &str| Category {
        name: name.into(),
        extensions: exts.split(',').map(|e| e.trim().to_string()).collect(),
        dir: String::new(),
    };
    vec![
        mk("视频", "mp4,mkv,avi,mov,wmv,flv,webm,m4v,ts,rmvb"),
        mk("音频", "mp3,flac,wav,aac,ogg,m4a,wma,opus"),
        mk("图片", "jpg,jpeg,png,gif,webp,bmp,svg,ico,tiff"),
        mk("文档", "pdf,doc,docx,xls,xlsx,ppt,pptx,txt,md,epub,mobi,csv,rtf"),
        mk("压缩包", "zip,rar,7z,tar,gz,xz,bz2,zst,iso"),
        mk("程序", "exe,msi,apk,dmg,deb,rpm,appimage,bat,sh"),
        mk("其他", ""),
    ]
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "d_threads")]
    pub threads: usize,        // 直链并发线程，1..=32，默认 8
    #[serde(default = "d_true")]
    pub classify: bool,        // 按类型自动分文件夹
    #[serde(default = "d_true")]
    pub clipboard_watch: bool, // 剪贴板识别链接
    #[serde(default)]
    pub download_dir: String,
    #[serde(default = "d_concurrent")]
    pub max_concurrent: usize, // 同时下载任务数 1..=10，超出的排队
    #[serde(default)]
    pub speed_limit_kbps: u64, // 全局限速 KB/s，0 = 不限
    #[serde(default)]
    pub proxy_url: String,     // http://或 socks5://，留空跟随系统
    #[serde(default = "d_timeout")]
    pub connect_timeout_secs: u64,
    #[serde(default = "d_retry")]
    pub retry_count: u32,      // 段失败自动重试次数
    #[serde(default = "d_true")]
    pub notify_on_complete: bool,
    // ---- v0.2.3 新增（全部带 default，旧设置文件兼容）----
    #[serde(default = "default_categories")]
    pub categories: Vec<Category>, // 自定义分类表，顺序即匹配优先级
    #[serde(default = "d_rename")]
    pub file_exists: String, // rename 自动改名 / overwrite 覆盖 / skip 跳过
    #[serde(default = "d_ua")]
    pub user_agent: String, // chrome/firefox/edge/safari/blankdown/custom
    #[serde(default)]
    pub user_agent_custom: String,
    #[serde(default = "d_true")]
    pub notify_progress: bool, // 通知栏常驻下载进度（安卓前台服务）
    #[serde(default = "d_true")]
    pub notify_on_error: bool, // 任务失败通知
    #[serde(default)]
    pub keep_awake: bool, // 下载时保持屏幕常亮
    #[serde(default)]
    pub resume_on_start: bool, // 启动时自动继续未完成任务
    #[serde(default)]
    pub auto_clean_done_days: u64, // 已完成记录保留天数，0=从不自动清理
    #[serde(default = "d_true")]
    pub bt_enabled: bool, // 启用种子/磁力
    #[serde(default = "d_true")]
    pub bt_dht: bool, // DHT 找源（关掉后新会话生效）
    #[serde(default = "d_true")]
    pub bt_seed_enabled: bool, // 下完自动做种
    #[serde(default)]
    pub bt_seed_ratio_x100: u64, // 分享率上限×100（100=1.0），0=不限
    #[serde(default)]
    pub bt_seed_time_mins: u64, // 做种时长上限（分钟），0=不限
    #[serde(default)]
    pub bt_upload_limit_kbps: u64, // 种子上传限速 KB/s，0=不限
    #[serde(default)]
    pub bt_trackers: String, // 额外 Tracker，每行一个（新会话生效）
    // ---- v0.2.3 第二批（全部带 default，旧设置文件兼容）----
    #[serde(default = "d_retry_interval")]
    pub retry_interval_secs: u64, // 段失败重试基础间隔秒，实际等待=间隔×连续失败次数（封顶60秒），0=立刻重试
    #[serde(default)]
    pub follow_last_dir: bool, // 新任务跟随上次保存位置（last_save_dir），优先于分类目录
    #[serde(default)]
    pub last_save_dir: String, // 最近一次任务实际落盘目录，核心自动记住
    #[serde(default)]
    pub silent_download: bool, // 免打扰：剪贴板识别到可下链接直接建任务，不弹窗询问
    #[serde(default)]
    pub clipboard_extensions: Vec<String>, // 剪贴板只监视这些扩展名（空=全部；磁力不受此限）
    #[serde(default)]
    pub hash_check: bool, // 直链下完自动算 SHA-256 并在任务详情下发
    #[serde(default)]
    pub wifi_only: bool, // 仅 Wi-Fi 下载（安卓层执行，核心只存取）
    #[serde(default)]
    pub low_battery_stop: bool, // 低电量暂停（安卓层执行，核心只存取）
    #[serde(default = "d_true")]
    pub network_auto_retry: bool, // 断网失败的任务网络恢复后自动重试（探活+退避，有上限）
    // 注：bt_max_connections 没加——librqbit 8.1 没有连接数上限接口（PeerConnectionOptions 只有超时），不留假设置。
}
impl Default for Settings {
    fn default() -> Self {
        Settings {
            threads: 8,
            classify: true,
            clipboard_watch: true,
            download_dir: default_download_dir().to_string_lossy().into_owned(),
            max_concurrent: 3,
            speed_limit_kbps: 0,
            proxy_url: String::new(),
            connect_timeout_secs: 15,
            retry_count: 5,
            notify_on_complete: true,
            categories: default_categories(),
            file_exists: d_rename(),
            user_agent: d_ua(),
            user_agent_custom: String::new(),
            notify_progress: true,
            notify_on_error: true,
            keep_awake: false,
            resume_on_start: false,
            auto_clean_done_days: 0,
            bt_enabled: true,
            bt_dht: true,
            bt_seed_enabled: true,
            bt_seed_ratio_x100: 0,
            bt_seed_time_mins: 0,
            bt_upload_limit_kbps: 0,
            bt_trackers: String::new(),
            retry_interval_secs: d_retry_interval(),
            follow_last_dir: false,
            last_save_dir: String::new(),
            silent_download: false,
            clipboard_extensions: Vec::new(),
            hash_check: false,
            wifi_only: false,
            low_battery_stop: false,
            network_auto_retry: true,
        }
    }
}
impl Settings {
    fn normalize(&mut self) {
        self.threads = self.threads.clamp(1, 32);
        self.max_concurrent = self.max_concurrent.clamp(1, 10);
        self.connect_timeout_secs = self.connect_timeout_secs.clamp(3, 120);
        self.retry_count = self.retry_count.min(20);
        if !matches!(self.file_exists.as_str(), "rename" | "overwrite" | "skip") {
            self.file_exists = d_rename();
        }
        if !matches!(self.user_agent.as_str(), "chrome" | "firefox" | "edge" | "safari" | "blankdown" | "custom") {
            self.user_agent = d_ua();
        }
        self.bt_seed_ratio_x100 = self.bt_seed_ratio_x100.min(100_000);
        self.bt_seed_time_mins = self.bt_seed_time_mins.min(60 * 24 * 365);
        self.retry_interval_secs = self.retry_interval_secs.min(300);
        self.last_save_dir = self.last_save_dir.trim().to_string();
        let mut ext_seen = std::collections::HashSet::new();
        self.clipboard_extensions = self.clipboard_extensions.iter()
            .map(|e| e.trim().trim_start_matches('.').to_lowercase())
            .filter(|e| !e.is_empty() && e.len() <= 16 && e.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') && ext_seen.insert(e.clone()))
            .take(64)
            .collect();
        // 分类表清理：名字去空去重、扩展名统一小写去点、最多 32 类
        let mut seen = std::collections::HashSet::new();
        self.categories.retain(|c| {
            let n = c.name.trim();
            !n.is_empty() && n.chars().count() <= 20 && seen.insert(n.to_string())
        });
        for c in &mut self.categories {
            c.name = c.name.trim().to_string();
            c.dir = c.dir.trim().to_string();
            let mut ext_seen = std::collections::HashSet::new();
            c.extensions = c.extensions.iter()
                .map(|e| e.trim().trim_start_matches('.').to_lowercase())
                .filter(|e| !e.is_empty() && e.len() <= 16 && e.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') && ext_seen.insert(e.clone()))
                .collect();
        }
        self.categories.truncate(32);
        if self.categories.is_empty() {
            self.categories = default_categories();
        }
    }
    /// 只按扩展名命中分类，没命中返回 None（种子落盘判断用，避免无扩展名一律进“其他”）。
    fn match_category_opt(&self, filename: &str) -> Option<Category> {
        let ext = Path::new(filename).extension()
            .map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if ext.is_empty() {
            return None;
        }
        self.categories.iter().find(|c| c.extensions.iter().any(|e| e == &ext)).cloned()
    }
    /// 按分类表匹配文件名，返回命中的分类；没命中返回名为“其他”的分类或最后一类。
    fn match_category(&self, filename: &str) -> Category {
        self.match_category_opt(filename)
            .or_else(|| self.categories.iter().find(|c| c.name == "其他").cloned())
            .unwrap_or_else(|| self.categories.last().cloned().unwrap_or_else(|| default_categories().pop().unwrap()))
    }
    /// 新任务实际保存目录，优先级：任务单独指定 > 跟随上次位置 > 分类目录 > 下载目录。
    fn resolve_save_dir(&self, filename: &str, explicit: Option<&str>) -> PathBuf {
        if let Some(d) = explicit.map(|d| d.trim()).filter(|d| !d.is_empty()) {
            return PathBuf::from(d);
        }
        if self.follow_last_dir && !self.last_save_dir.trim().is_empty() {
            return PathBuf::from(self.last_save_dir.trim());
        }
        if self.classify {
            self.category_dir(&self.match_category(filename))
        } else {
            PathBuf::from(&self.download_dir)
        }
    }
    /// 剪贴板扩展名过滤：列表为空全放行；磁力没有扩展名，始终放行。
    fn clipboard_link_allowed(&self, url: &str) -> bool {
        if self.clipboard_extensions.is_empty() || url.starts_with("magnet:") {
            return true;
        }
        let path = url.split(['?', '#']).next().unwrap_or(url);
        let ext = Path::new(path).extension()
            .map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        !ext.is_empty() && self.clipboard_extensions.iter().any(|e| e == &ext)
    }
    /// 分类实际落盘目录：dir 是绝对路径就用它，留空用分类名，相对名拼在下载目录下。
    fn category_dir(&self, cat: &Category) -> PathBuf {
        let base = PathBuf::from(&self.download_dir);
        let d = if cat.dir.is_empty() { cat.name.clone() } else { cat.dir.clone() };
        let p = PathBuf::from(&d);
        if p.is_absolute() { p } else { base.join(p) }
    }
    fn ua_string(&self) -> String {
        match self.user_agent.as_str() {
            "firefox" => UA_ALT.into(),
            "edge" => "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0".into(),
            "safari" => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15".into(),
            "blankdown" => format!("BlankDown/{}", env!("CARGO_PKG_VERSION")),
            "custom" if !self.user_agent_custom.trim().is_empty() => self.user_agent_custom.trim().to_string(),
            _ => UA_BROWSER.into(),
        }
    }
}
fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
fn default_download_dir() -> PathBuf {
    let d = home_dir().join("Downloads");
    if d.exists() { d } else { home_dir().join("LiubaiDownloads") }
}
fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("LIUBAI_DATA_DIR") {
        return PathBuf::from(d);
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

// ---------- 分类（借鉴 FDM / FluxDown 自定义分类，代码自写） ----------
pub fn classify_dir(filename: &str) -> String {
    Settings::default().match_category(filename).name
}

/// 实际下载用时累计：只在真正在下（probing/downloading）时走表，
/// 暂停/排队/完成/失败都不计。状态切换时结算，持久化只存累计毫秒，
/// 重启后从累计值接着算，暂停多久都不掺水。
pub struct ActiveClock {
    accumulated_ms: AtomicU64,
    since: Mutex<Option<Instant>>,
}
impl ActiveClock {
    fn new(accumulated_ms: u64) -> Self {
        ActiveClock { accumulated_ms: AtomicU64::new(accumulated_ms), since: Mutex::new(None) }
    }
    fn start_at(&self, now: Instant) {
        let mut g = self.since.lock().unwrap();
        if g.is_none() {
            *g = Some(now);
        }
    }
    fn stop_at(&self, now: Instant) {
        let mut g = self.since.lock().unwrap();
        if let Some(t) = g.take() {
            self.accumulated_ms.fetch_add(now.saturating_duration_since(t).as_millis() as u64, Ordering::SeqCst);
        }
    }
    fn elapsed_ms_at(&self, now: Instant) -> u64 {
        let base = self.accumulated_ms.load(Ordering::SeqCst);
        match *self.since.lock().unwrap() {
            Some(t) => base + now.saturating_duration_since(t).as_millis() as u64,
            None => base,
        }
    }
    fn start(&self) { self.start_at(Instant::now()); }
    fn stop(&self) { self.stop_at(Instant::now()); }
    fn elapsed_secs(&self) -> u64 { self.elapsed_ms_at(Instant::now()) / 1000 }
    fn snapshot_ms(&self) -> u64 { self.elapsed_ms_at(Instant::now()) }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}

fn sanitize_filename(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) || (c as u32) < 32 { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches('.').to_string();
    if s.is_empty() { s = "download".into(); }
    if s.chars().count() > 180 {
        s = s.chars().take(180).collect();
    }
    s
}
/// 从链接里提取可区分信息：版本号（v0.2.1 / 0.2.1）优先，其次日期。
fn distinguishing_tag(url: &str) -> Option<String> {
    let decoded = percent_decode(url);
    let bytes: Vec<char> = decoded.chars().collect();
    // 版本号：数字.数字(.数字){0,2}，前面可带 v
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut parts = 0;
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == '.') {
                if bytes[j] == '.' { parts += 1; }
                j += 1;
            }
            let cand: String = bytes[start..j].iter().collect();
            let cand = cand.trim_end_matches('.');
            if parts >= 1 && cand.split('.').all(|x| !x.is_empty() && x.len() <= 4) && cand.len() >= 3 {
                // 排除日期样 2026.12.26 交给下面日期逻辑也行，版本号优先直接用
                return Some(format!("v{cand}"));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    // 日期 YYYYMMDD / YYYY-MM-DD
    for w in decoded.split(|c: char| !c.is_ascii_digit() && c != '-') {
        let digits: String = w.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() == 8 && (digits.starts_with("20") || digits.starts_with("19")) {
            return Some(digits);
        }
    }
    None
}

fn short_url_tag(url: &str) -> String {
    // FNV-1a 短哈希，区分同名不同链接，又不像 (1)(2) 那么无脑
    let mut h: u64 = 0xcbf29ce484222325;
    for b in url.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:06x}", h & 0xffffff)
}

/// 同名处理：同名但链接/大小不同是不同文件，命名带版本号/日期/大小/链接短标区分，
/// 不无脑加 (1)(2)；只有实在区分不开才退回括号数字。
fn unique_path(dir: &Path, filename: &str) -> PathBuf {
    unique_path_for(dir, filename, "", None)
}
fn unique_path_for(dir: &Path, filename: &str, url: &str, total: Option<u64>) -> PathBuf {
    let p = dir.join(filename);
    if !p.exists() && !part_path(&p).exists() {
        return p;
    }
    let stem = Path::new(filename).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = Path::new(filename).extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    let mut tags: Vec<String> = Vec::new();
    if let Some(t) = distinguishing_tag(url) {
        // 文件名里已经带这个版本就不用重复加
        if !stem.contains(&t) && !stem.contains(t.trim_start_matches('v')) {
            tags.push(t);
        }
    }
    if let Some(total) = total.filter(|t| *t > 0) {
        tags.push(format!("{}MB", (total as f64 / 1048576.0).round() as u64));
    }
    if !url.is_empty() {
        tags.push(short_url_tag(url));
    }
    for tag in &tags {
        let p = dir.join(format!("{stem}-{tag}{ext}"));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    if tags.len() >= 2 {
        let p = dir.join(format!("{stem}-{}{ext}", tags.join("-")));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    for i in 1..1000 {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    dir.join(filename)
}
/// 文件已存在三档的统一落盘解析：skip 返回已有文件（不下载），
/// overwrite 用原名（完成时覆盖），rename 智能改名避开已有文件。
enum Target {
    Path(PathBuf),
    Skip(PathBuf),
}
fn resolve_target(dir: &Path, filename: &str, url: &str, total: Option<u64>, file_exists: &str) -> Target {
    let p = dir.join(filename);
    match file_exists {
        "skip" if p.exists() => Target::Skip(p),
        "overwrite" => Target::Path(p),
        _ => Target::Path(unique_path_for(dir, filename, url, total)),
    }
}

/// 记住最近一次实际落盘目录（follow_last_dir 的依据），变了才写盘。
fn remember_last_save_dir(dir: &Path) {
    let app = app();
    let mut s = app.settings.lock().unwrap();
    let d = dir.to_string_lossy().into_owned();
    if s.last_save_dir != d {
        s.last_save_dir = d;
        save_settings(&s);
    }
}

fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}
fn sidecar_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".liubai.json");
    PathBuf::from(s)
}

// ---------- 任务模型 ----------
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Probing,
    Downloading,
    Queued,
    Paused,
    Done,
    Error,
    Scheduled, // 定时下载：等 scheduled_at 到点自动开始（不走表、不占并发）
}
impl TaskState {
    fn as_str(&self) -> &'static str {
        match self {
            TaskState::Probing => "probing",
            TaskState::Downloading => "downloading",
            TaskState::Queued => "queued",
            TaskState::Paused => "paused",
            TaskState::Done => "done",
            TaskState::Error => "error",
            TaskState::Scheduled => "scheduled",
        }
    }
}

pub struct Segment {
    start: u64,
    end: AtomicU64,   // exclusive，可被 work-stealing 缩小
    done: AtomicU64,  // 本段已下字节
    active: AtomicBool,
}
impl Segment {
    fn remaining(&self) -> u64 {
        self.end.load(Ordering::SeqCst).saturating_sub(self.start + self.done.load(Ordering::SeqCst))
    }
}

pub struct HttpTask {
    url: String,
    headers: Vec<(String, String)>, // Cookie/Referer 等（浏览器接管时带入）
    name: Mutex<String>,
    path: Mutex<Option<PathBuf>>,
    total: AtomicU64,
    downloaded: AtomicU64,
    state: Mutex<TaskState>,
    error: Mutex<Option<String>>,
    notice: Mutex<Option<String>>, // 如“服务器只支持单段”
    segments: Mutex<Vec<Arc<Segment>>>,
    segments_created: AtomicUsize,
    paused: AtomicBool,
    cancelled: AtomicBool,
    failed: AtomicBool,
    running: AtomicBool,
    range_mode: AtomicBool, // 探测确认支持 Range 后置 true，动态分段
    final_name: Mutex<Option<String>>, // 探测补全的准确文件名（完成时改名用）
    speed_sample: Mutex<(Instant, u64, f64)>,
    last_progress: Mutex<Instant>, // 最近一次真正写进数据的时刻，判断报错是否已过期
    clock: ActiveClock,            // 实际下载用时（暂停不计）
    finished_at: AtomicU64,        // 完成时刻 unix 秒，0=未完成（自动清理/做种时长用）
    save_dir: Mutex<Option<String>>, // 任务单独指定的保存目录，None=按设置（跟随上次/分类）
    speed_limit_kbps: AtomicU64,   // 单任务限速 KB/s，0=不限（与全局限速同时生效，取更严的实际效果）
    scheduled_at: AtomicU64,       // 定时开始 unix 秒，0=不定时
    hash_sha256: Mutex<Option<String>>, // 完成哈希（hash_check 开或手动算），详情下发
    limiter: RateLimiter,          // 单任务限速的时间片预约
    auto_retry_count: AtomicU32,   // 断网自动重试已用次数（有数据进展/手动继续清零）
    next_retry_at: AtomicU64,      // 下次自动探活重试时刻，0=未排
}

pub struct TorrentTask {
    url: String,
    name: Mutex<String>,
    handle: Mutex<Option<Arc<librqbit::ManagedTorrent>>>,
    state: Mutex<TaskState>,
    error: Mutex<Option<String>>,
    cached_downloaded: AtomicU64, // 没 handle 时（重启恢复）显示的历史进度
    cached_total: AtomicU64,
    clock: ActiveClock,
    finished_at: AtomicU64,
    seed_stopped: AtomicBool, // 已按做种策略停掉，避免监控线程反复 pause
    save_dir: Mutex<Option<String>>,
    speed_limit_kbps: AtomicU64, // 单任务限速：入引擎时经 AddTorrentOptions.ratelimits 生效，运行时改下次入引擎生效
    scheduled_at: AtomicU64,
    auto_retry_count: AtomicU32,
    next_retry_at: AtomicU64,
}

pub enum TaskKind {
    Http(Arc<HttpTask>),
    Torrent(Arc<TorrentTask>),
}
pub struct TaskEntry {
    id: u64,
    kind: TaskKind,
}

pub struct App {
    settings: Mutex<Settings>,
    tasks: Mutex<Vec<Arc<TaskEntry>>>,
    next_id: AtomicU64,
    clipboard_pending: Mutex<Option<String>>,
    clipboard_seen: Mutex<String>,
    clipboard_dismissed: Mutex<std::collections::HashSet<String>>,
    clipboard_notice: Mutex<Option<String>>, // 链接不能下时的具体原因
    clipboard_gen: AtomicU64, // 只认最新一条，旧探测结果作废
    torrent_session: Mutex<Option<Arc<librqbit::Session>>>,
    runtime: tokio::runtime::Runtime,
}

static APP: OnceLock<Arc<App>> = OnceLock::new();

pub fn app() -> Arc<App> {
    APP.get_or_init(|| {
        let settings = load_settings();
        let (restored, max_id) = load_tasks();
        Arc::new(App {
            settings: Mutex::new(settings),
            tasks: Mutex::new(restored),
            next_id: AtomicU64::new(max_id + 1),
            clipboard_pending: Mutex::new(None),
            clipboard_seen: Mutex::new(String::new()),
            clipboard_dismissed: Mutex::new(std::collections::HashSet::new()),
            clipboard_notice: Mutex::new(None),
            clipboard_gen: AtomicU64::new(0),
            torrent_session: Mutex::new(None),
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        })
    })
    .clone()
}

fn settings_path() -> PathBuf {
    data_dir().join("liubai-settings.json")
}
fn load_settings() -> Settings {
    let mut s: Settings = std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    s.normalize();
    if s.download_dir.is_empty() {
        s.download_dir = default_download_dir().to_string_lossy().into_owned();
    }
    s
}
fn current_settings() -> Settings { app().settings.lock().unwrap().clone() }
fn save_settings(s: &Settings) {
    if let Ok(t) = serde_json::to_string_pretty(s) {
        let _ = std::fs::write(settings_path(), t);
    }
}

// ---------- 任务历史持久化（重启不丢） ----------
#[derive(Clone, Serialize, Deserialize)]
struct SavedTask {
    id: u64,
    kind: String,
    url: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    total: u64,
    #[serde(default)]
    downloaded: u64,
    state: TaskState,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    notice: Option<String>,
    #[serde(default)]
    segments: Vec<(u64, u64, u64)>,
    #[serde(default)]
    active_ms: u64, // 实际下载累计毫秒（旧文件没有 = 0）
    #[serde(default)]
    finished_at: u64,
    // ---- v0.2.3 第二批（旧任务文件没有 = 默认）----
    #[serde(default)]
    save_dir: Option<String>,
    #[serde(default)]
    speed_limit_kbps: u64,
    #[serde(default)]
    scheduled_at: u64,
    #[serde(default)]
    hash_sha256: Option<String>,
    #[serde(default)]
    auto_retry_count: u32,
}
fn tasks_path() -> PathBuf { data_dir().join("liubai-tasks.json") }

fn snapshot_saved_tasks() -> Vec<SavedTask> {
    let app = app();
    let tasks = app.tasks.lock().unwrap();
    tasks.iter().map(|e| match &e.kind {
        TaskKind::Http(t) => SavedTask {
            id: e.id, kind: "http".into(), url: t.url.clone(), headers: t.headers.clone(),
            name: t.name.lock().unwrap().clone(),
            path: t.path.lock().unwrap().as_ref().map(|p| p.to_string_lossy().into_owned()),
            total: t.total.load(Ordering::SeqCst),
            downloaded: t.downloaded.load(Ordering::SeqCst),
            state: *t.state.lock().unwrap(),
            error: t.error.lock().unwrap().clone(),
            notice: t.notice.lock().unwrap().clone(),
            segments: t.segments.lock().unwrap().iter()
                .map(|sg| (sg.start, sg.end.load(Ordering::SeqCst), sg.done.load(Ordering::SeqCst))).collect(),
            active_ms: t.clock.snapshot_ms(),
            finished_at: t.finished_at.load(Ordering::SeqCst),
            save_dir: t.save_dir.lock().unwrap().clone(),
            speed_limit_kbps: t.speed_limit_kbps.load(Ordering::SeqCst),
            scheduled_at: t.scheduled_at.load(Ordering::SeqCst),
            hash_sha256: t.hash_sha256.lock().unwrap().clone(),
            auto_retry_count: t.auto_retry_count.load(Ordering::SeqCst),
        },
        TaskKind::Torrent(t) => {
            let (mut dl, mut tot) = (t.cached_downloaded.load(Ordering::SeqCst), t.cached_total.load(Ordering::SeqCst));
            if let Some(h) = t.handle.lock().unwrap().as_ref() {
                let st = h.stats();
                dl = st.progress_bytes; tot = st.total_bytes;
                t.cached_downloaded.store(dl, Ordering::SeqCst);
                t.cached_total.store(tot, Ordering::SeqCst);
            }
            SavedTask {
                id: e.id, kind: "torrent".into(), url: t.url.clone(), headers: Vec::new(),
                name: t.name.lock().unwrap().clone(), path: None,
                total: tot, downloaded: dl,
                state: *t.state.lock().unwrap(),
                error: t.error.lock().unwrap().clone(),
                notice: None, segments: Vec::new(),
                active_ms: t.clock.snapshot_ms(),
                finished_at: t.finished_at.load(Ordering::SeqCst),
                save_dir: t.save_dir.lock().unwrap().clone(),
                speed_limit_kbps: t.speed_limit_kbps.load(Ordering::SeqCst),
                scheduled_at: t.scheduled_at.load(Ordering::SeqCst),
                hash_sha256: None,
                auto_retry_count: t.auto_retry_count.load(Ordering::SeqCst),
            }
        }
    }).collect()
}

fn save_tasks() {
    let saved = snapshot_saved_tasks();
    if let Ok(text) = serde_json::to_string(&saved) {
        let tmp = data_dir().join("liubai-tasks.json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, tasks_path());
        }
    }
}

fn load_tasks() -> (Vec<Arc<TaskEntry>>, u64) {
    let list: Vec<SavedTask> = std::fs::read_to_string(tasks_path())
        .ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let max_id = list.iter().map(|t| t.id).max().unwrap_or(0);
    (list.into_iter().map(|st| entry_from_saved(st, None)).collect(), max_id)
}

/// 由持久化记录恢复任务（启动加载与备份导入共用）。
/// 下载中/探测中/排队恢复为已暂停可续传；定时任务保持定时（到点由后台 tick 启动，
/// 过期未执行的重启后 tick 立刻启动）；已完成但文件不在了标失败。
fn entry_from_saved(st: SavedTask, id_override: Option<u64>) -> Arc<TaskEntry> {
    let id = id_override.unwrap_or(st.id);
    if st.kind == "torrent" {
        // 种子重启后先以历史状态展示，点继续重新入引擎（已下部分靠校验续上）
        let state = match st.state {
            TaskState::Done => TaskState::Done,
            TaskState::Error => TaskState::Error,
            TaskState::Scheduled if st.scheduled_at > 0 => TaskState::Scheduled,
            _ => TaskState::Paused,
        };
        Arc::new(TaskEntry { id, kind: TaskKind::Torrent(Arc::new(TorrentTask {
            url: st.url, name: Mutex::new(st.name), handle: Mutex::new(None),
            state: Mutex::new(state), error: Mutex::new(st.error),
            cached_downloaded: AtomicU64::new(st.downloaded),
            cached_total: AtomicU64::new(st.total),
            clock: ActiveClock::new(st.active_ms),
            finished_at: AtomicU64::new(st.finished_at),
            seed_stopped: AtomicBool::new(state == TaskState::Done),
            save_dir: Mutex::new(st.save_dir),
            speed_limit_kbps: AtomicU64::new(st.speed_limit_kbps),
            scheduled_at: AtomicU64::new(st.scheduled_at),
            auto_retry_count: AtomicU32::new(st.auto_retry_count),
            next_retry_at: AtomicU64::new(0),
        })) })
    } else {
        let path = st.path.as_ref().map(PathBuf::from);
        let mut state = st.state;
        let mut error = st.error;
        match state {
            TaskState::Done => {
                if path.as_ref().map(|p| !p.exists()).unwrap_or(true) {
                    state = TaskState::Error;
                    error = Some("文件不在了，可能被移动或删了。点继续可重新下载。".into());
                }
            }
            TaskState::Error => {}
            TaskState::Scheduled if st.scheduled_at > 0 => {}
            _ => state = TaskState::Paused, // 下到一半关的，恢复为已暂停可续传
        }
        let segs: Vec<Arc<Segment>> = st.segments.iter()
            .map(|&(start, end, done)| Arc::new(Segment {
                start, end: AtomicU64::new(end), done: AtomicU64::new(done),
                active: AtomicBool::new(false),
            })).collect();
        let downloaded = if segs.is_empty() { st.downloaded }
            else { segs.iter().map(|x| x.done.load(Ordering::SeqCst)).sum() };
        let range_mode = segs.len() > 1 || (st.total > 0 && segs.len() == 1 && segs[0].end.load(Ordering::SeqCst) != u64::MAX);
        Arc::new(TaskEntry { id, kind: TaskKind::Http(Arc::new(HttpTask {
            url: st.url, headers: st.headers,
            name: Mutex::new(st.name), path: Mutex::new(path),
            total: AtomicU64::new(st.total),
            downloaded: AtomicU64::new(downloaded),
            state: Mutex::new(state), error: Mutex::new(error),
            notice: Mutex::new(st.notice),
            segments_created: AtomicUsize::new(segs.len()),
            segments: Mutex::new(segs),
            paused: AtomicBool::new(state == TaskState::Paused || state == TaskState::Scheduled),
            cancelled: AtomicBool::new(false), failed: AtomicBool::new(false),
            running: AtomicBool::new(false),
            range_mode: AtomicBool::new(range_mode),
            final_name: Mutex::new(None),
            speed_sample: Mutex::new((Instant::now(), downloaded, 0.0)),
            last_progress: Mutex::new(Instant::now()),
            clock: ActiveClock::new(st.active_ms),
            finished_at: AtomicU64::new(st.finished_at),
            save_dir: Mutex::new(st.save_dir),
            speed_limit_kbps: AtomicU64::new(st.speed_limit_kbps),
            scheduled_at: AtomicU64::new(st.scheduled_at),
            hash_sha256: Mutex::new(st.hash_sha256),
            limiter: RateLimiter::new(),
            auto_retry_count: AtomicU32::new(st.auto_retry_count),
            next_retry_at: AtomicU64::new(0),
        })) })
    }
}

// ---------- 直链探测（智能接管判断也用它） ----------
pub struct Probe {
    pub total: Option<u64>,
    pub range_ok: bool,
    pub filename: String,
    pub content_type: String,
    pub status: u16,
    pub final_url: String,
}

fn agent() -> ureq::Agent {
    // 用系统证书库（企业/校园网代理的证书也能认），安卓上用内置 Mozilla 根证书
    #[cfg(not(target_os = "android"))]
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    #[cfg(target_os = "android")]
    let tls = ureq::tls::TlsConfig::builder().build();
    // 按（代理， 超时）缓存 Agent：连接池复用，设置改了自动换新 Agent 生效
    let cs = current_settings();
    let (proxy_url, timeout) = (cs.proxy_url.trim().to_string(), cs.connect_timeout_secs);
    static AGENT: OnceLock<Mutex<Option<(String, u64, ureq::Agent)>>> = OnceLock::new();
    let cache = AGENT.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().unwrap();
    if let Some((p, t, ag)) = &*guard {
        if *p == proxy_url && *t == timeout {
            return ag.clone();
        }
    }
    let mut builder = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(timeout)))
        .timeout_recv_response(Some(Duration::from_secs(timeout.saturating_mul(2).max(30))))
        .max_redirects(10)
        .tls_config(tls);
    if !proxy_url.is_empty() {
        if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
            builder = builder.proxy(Some(proxy));
        }
    }
    // 代理留空：不覆盖，ureq 默认跟随系统环境变量
    let ag: ureq::Agent = builder.build().into();
    *guard = Some((proxy_url, timeout, ag.clone()));
    ag
}

/// 限速：虚拟时间片预约，多 worker 共享一个额度。全局一份、每任务一份，
/// 两边都预约、睡更长的那个，全局与单任务限速同时真生效。
pub struct RateLimiter {
    slot: Mutex<Instant>,
}
impl RateLimiter {
    fn new() -> Self {
        RateLimiter { slot: Mutex::new(Instant::now()) }
    }
    fn reserve(&self, n: u64, kbps: u64) -> Duration {
        if kbps == 0 || n == 0 {
            return Duration::ZERO;
        }
        let mut next = self.slot.lock().unwrap();
        let now = Instant::now();
        let start = (*next).max(now);
        let dur = Duration::from_secs_f64(n as f64 / (kbps as f64 * 1024.0));
        // 预约最多领先 2 秒，避免改设置后长时间还债
        *next = (start + dur).min(now + Duration::from_secs(2));
        start.saturating_duration_since(now)
    }
}
fn global_limiter() -> &'static RateLimiter {
    static LIMITER: OnceLock<RateLimiter> = OnceLock::new();
    LIMITER.get_or_init(RateLimiter::new)
}
fn rate_limit_task(task: &HttpTask, n: u64) {
    let wait_global = global_limiter().reserve(n, current_settings().speed_limit_kbps);
    let wait_task = task.limiter.reserve(n, task.speed_limit_kbps.load(Ordering::SeqCst));
    let wait = wait_global.max(wait_task);
    if !wait.is_zero() {
        std::thread::sleep(wait);
    }
}

fn filename_from(url: &str, headers: &ureq::http::HeaderMap) -> String {
    if let Some(cd) = headers.get("content-disposition").and_then(|v| v.to_str().ok()) {
        // filename*=UTF-8''xxx 优先
        for part in cd.split(';') {
            let part = part.trim();
            if let Some(v) = part.strip_prefix("filename*=") {
                let v = v.trim_matches('"');
                let v = v.split("''").nth(1).unwrap_or(v);
                return sanitize_filename(&percent_decode(v));
            }
        }
        for part in cd.split(';') {
            let part = part.trim();
            if let Some(v) = part.strip_prefix("filename=") {
                return sanitize_filename(&percent_decode(v.trim_matches('"')));
            }
        }
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or("");
    let name = sanitize_filename(&percent_decode(last));
    if name.is_empty() || !name.contains('.') {
        "download.bin".into()
    } else {
        name
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 探测：先 HEAD（不消耗一次性链接），不行再 Range 0-0。
/// 返回 Err(友好报错) 表示下不了。
pub fn probe(url: &str, extra_headers: &[(String, String)]) -> Result<Probe, String> {
    let mut last_err = String::new();
    let primary_ua = current_settings().ua_string();
    let alt_ua = if primary_ua == UA_ALT { UA_BROWSER.to_string() } else { UA_ALT.to_string() };
    for (attempt, ua) in [primary_ua.as_str(), alt_ua.as_str()].iter().enumerate() {
        match probe_once(url, extra_headers, ua) {
            Ok(p) => return Ok(p),
            Err(e) => {
                last_err = e;
                if attempt == 0 {
                    std::thread::sleep(Duration::from_millis(600));
                }
            }
        }
    }
    Err(last_err)
}

fn probe_once(url: &str, extra: &[(String, String)], ua: &str) -> Result<Probe, String> {
    let ag = agent();
    // 1) HEAD
    let mut req = ag.head(url).header("User-Agent", ua).header("Accept-Encoding", "identity");
    for (k, v) in extra {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Ok(resp) = req.call() {
        let status = resp.status().as_u16();
        if status < 400 {
            let h = resp.headers();
            let total = h.get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
            let range_ok = h
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.to_lowercase().contains("bytes"))
                .unwrap_or(false);
            let ct = h.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let filename = filename_from(url, h);
            let final_url = url.to_string();
            if total.is_some() {
                return Ok(Probe { total, range_ok, filename, content_type: ct, status, final_url });
            }
        }
    }
    // 2) Range 0-0
    let mut req = ag.get(url).header("User-Agent", ua).header("Accept-Encoding", "identity").header("Range", "bytes=0-0");
    for (k, v) in extra {
        req = req.header(k.as_str(), v.as_str());
    }
    let mut resp = req.call().map_err(|e| friendly_http_error(&e))?;
    let status = resp.status().as_u16();
    let h = resp.headers().clone();
    let ct = h.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let filename = filename_from(url, &h);
    let final_url = url.to_string();
    if status == 206 {
        let total = h
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next().and_then(|t| t.parse().ok()));
        let _ = resp.body_mut().read_to_vec();
        return Ok(Probe { total, range_ok: true, filename, content_type: ct, status, final_url });
    }
    if status == 200 {
        let total = h.get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
        // 不读 body，避免把整个文件下下来；直接丢弃连接
        return Ok(Probe { total, range_ok: false, filename, content_type: ct, status, final_url });
    }
    Err(format!("服务器返回 {status}，链接可能已失效或需要登录。可以复制链接到浏览器确认能下，再手动粘贴添加。"))
}

fn friendly_http_error(e: &ureq::Error) -> String {
    let s = e.to_string();
    if s.contains("403") {
        "服务器拒绝访问（403），可能需要登录或链接已过期。可以先在浏览器里登录，再复制链接手动添加。".into()
    } else if s.contains("404") {
        "文件不存在（404），链接可能已失效。".into()
    } else if s.contains("timed out") || s.contains("timeout") {
        "连接超时，网络或服务器太慢，已自动重试仍失败。可以稍后再试。".into()
    } else {
        format!("下载失败：{s}。可以复制链接到浏览器确认能下，再手动粘贴添加。")
    }
}

/// 智能接管判断：能下才接管，不能下放行给浏览器。
pub fn judge_takeover(url: &str, extra: &[(String, String)]) -> (bool, String) {
    let lower = url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return (false, "不是直链".into());
    }
    match probe(url, extra) {
        Ok(p) => {
            if p.content_type.contains("text/html") {
                return (false, "返回的是网页不是文件，交给浏览器".into());
            }
            if p.total.is_none() && !p.range_ok {
                return (false, "服务器不给文件大小也不支持断点续传（可能是流媒体），交给浏览器".into());
            }
            if p.total.map(|t| t < 1024 * 1024).unwrap_or(false) {
                return (false, "小文件浏览器下就够了".into());
            }
            (true, format!("可接管：{}，{}，{}", p.filename, p.total.map(|t| format!("{} 字节", t)).unwrap_or_default(), if p.range_ok { "支持多段" } else { "仅单段" }))
        }
        Err(e) => (false, format!("探测失败不接管：{e}")),
    }
}

// ---------- 直链下载引擎：动态分段 + work stealing（借鉴 IDM） ----------
fn initial_segments(total: u64, threads: usize) -> usize {
    if total <= 1024 * 1024 {
        1
    } else if total <= 8 * 1024 * 1024 {
        3.min(threads)
    } else if total <= 32 * 1024 * 1024 {
        4.min(threads)
    } else {
        // 大文件先按线程数切，之后靠 work stealing 动态增长段数
        threads
    }
    .max(1)
}

#[derive(Serialize, Deserialize)]
struct Sidecar {
    url: String,
    total: u64,
    segments: Vec<(u64, u64, u64)>, // start, end, done
}

fn save_sidecar(task: &HttpTask) {
    let path = task.path.lock().unwrap().clone();
    if let Some(path) = path {
        let segs: Vec<(u64, u64, u64)> = task
            .segments
            .lock()
            .unwrap()
            .iter()
            .map(|s| (s.start, s.end.load(Ordering::SeqCst), s.done.load(Ordering::SeqCst)))
            .collect();
        let sc = Sidecar { url: task.url.clone(), total: task.total.load(Ordering::SeqCst), segments: segs };
        if let Ok(t) = serde_json::to_string(&sc) {
            let _ = std::fs::write(sidecar_path(&path), t);
        }
    }
}

/// 建任务选项：单独保存目录 / 单任务限速 / 定时开始（unix 秒，0或已过=立刻）。
#[derive(Clone, Default)]
pub struct AddOptions {
    pub save_dir: Option<String>,
    pub speed_limit_kbps: u64,
    pub scheduled_at: u64,
}
impl AddOptions {
    fn is_scheduled(&self) -> bool {
        self.scheduled_at > now_unix()
    }
}

pub fn add_http(url: String, headers: Vec<(String, String)>) -> u64 {
    add_http_opts(url, headers, AddOptions::default())
}
pub fn add_http_opts(url: String, headers: Vec<(String, String)>, opts: AddOptions) -> u64 {
    let app = app();
    let id = app.next_id.fetch_add(1, Ordering::SeqCst);
    let scheduled = opts.is_scheduled();
    let task = Arc::new(HttpTask {
        name: Mutex::new(filename_from(&url, &ureq::http::HeaderMap::new())),
        url,
        headers,
        path: Mutex::new(None),
        total: AtomicU64::new(0),
        downloaded: AtomicU64::new(0),
        state: Mutex::new(if scheduled { TaskState::Scheduled } else { TaskState::Downloading }),
        error: Mutex::new(None),
        notice: Mutex::new(None),
        segments: Mutex::new(Vec::new()),
        segments_created: AtomicUsize::new(0),
        paused: AtomicBool::new(scheduled),
        cancelled: AtomicBool::new(false),
        failed: AtomicBool::new(false),
        running: AtomicBool::new(false),
        range_mode: AtomicBool::new(false),
        final_name: Mutex::new(None),
        speed_sample: Mutex::new((Instant::now(), 0, 0.0)),
        last_progress: Mutex::new(Instant::now()),
        clock: ActiveClock::new(0),
        finished_at: AtomicU64::new(0),
        save_dir: Mutex::new(opts.save_dir.clone()),
        speed_limit_kbps: AtomicU64::new(opts.speed_limit_kbps),
        scheduled_at: AtomicU64::new(if scheduled { opts.scheduled_at } else { 0 }),
        hash_sha256: Mutex::new(None),
        limiter: RateLimiter::new(),
        auto_retry_count: AtomicU32::new(0),
        next_retry_at: AtomicU64::new(0),
    });
    app.tasks.lock().unwrap().push(Arc::new(TaskEntry { id, kind: TaskKind::Http(task.clone()) }));
    save_tasks();
    if !scheduled {
        spawn_http(task);
    }
    id
}

/// 统一建任务入口（界面添加/批量导入/剪贴板免打扰共用）：
/// 校验链接、真重复（同链接正在下或已下完文件还在）拒绝，其余照常建。
pub fn add_link(link: &str, headers: Vec<(String, String)>, opts: AddOptions) -> Result<u64, String> {
    let link = link.trim();
    if !valid_download_link(link) {
        return Err("这不是有效的下载链接（要 http/https 直链或带哈希的磁力链接），没有创建任务。".into());
    }
    let app = app();
    let dup = app.tasks.lock().unwrap().iter().find_map(|e| {
        let (url, state, file_ok) = match &e.kind {
            TaskKind::Http(t) => (t.url.as_str(), *t.state.lock().unwrap(),
                t.path.lock().unwrap().as_ref().map(|p| p.exists()).unwrap_or(false)),
            TaskKind::Torrent(t) => (t.url.as_str(), *t.state.lock().unwrap(), true),
        };
        if url == link && (matches!(state, TaskState::Downloading | TaskState::Probing | TaskState::Queued | TaskState::Scheduled)
            || (state == TaskState::Done && file_ok)) {
            Some((e.id, state))
        } else { None }
    });
    if let Some((dup_id, st)) = dup {
        let msg = if st == TaskState::Done {
            format!("这个链接已经下过了（任务 {dup_id}），文件就在下载目录里，没有重复创建任务。想重下先删掉旧任务。")
        } else {
            format!("这个链接正在下载中（任务 {dup_id}），没有重复创建任务。")
        };
        return Err(msg);
    }
    Ok(if is_torrent_link(link) {
        add_torrent_opts(link.to_string(), opts)
    } else {
        add_http_opts(link.to_string(), headers, opts)
    })
}

fn active_http_count() -> usize {
    app().tasks.lock().unwrap().iter().filter(|e| match &e.kind {
        TaskKind::Http(t) => t.running.load(Ordering::SeqCst),
        _ => false,
    }).count()
}

fn spawn_http(task: Arc<HttpTask>) {
    if task.running.load(Ordering::SeqCst) {
        return;
    }
    // 定时任务没到点不启动（手动继续会先清 scheduled_at 再进来）
    if *task.state.lock().unwrap() == TaskState::Scheduled && task.scheduled_at.load(Ordering::SeqCst) > now_unix() {
        return;
    }
    // 同时下载任务数上限：超出的排队等，前面的下完自动接上
    let limit = current_settings().max_concurrent;
    if active_http_count() >= limit {
        task.paused.store(false, Ordering::SeqCst);
        task.clock.stop(); // 排队不算用时
        *task.state.lock().unwrap() = TaskState::Queued;
        save_tasks();
        return;
    }
    if task.running.swap(true, Ordering::SeqCst) {
        return;
    }
    task.paused.store(false, Ordering::SeqCst);
    task.failed.store(false, Ordering::SeqCst);
    task.clock.start(); // 真正开始下才走表
    std::thread::spawn(move || {
        run_http(&task);
        task.clock.stop(); // 暂停/完成/失败都在这里结算
        task.running.store(false, Ordering::SeqCst);
        save_tasks();
        promote_queued();
    });
}

fn promote_queued() {
    let limit = current_settings().max_concurrent;
    let queued: Vec<Arc<HttpTask>> = app().tasks.lock().unwrap().iter().filter_map(|e| match &e.kind {
        TaskKind::Http(t) if *t.state.lock().unwrap() == TaskState::Queued => Some(t.clone()),
        _ => None,
    }).collect();
    for t in queued {
        if active_http_count() >= limit { break; }
        spawn_http(t);
    }
}

fn run_http(task: &Arc<HttpTask>) {
    let app = app();
    let settings = app.settings.lock().unwrap().clone();
    // 已有路径说明是暂停后恢复，跳过探测
    let resumed = task.path.lock().unwrap().is_some()
        && (!task.segments.lock().unwrap().is_empty() || task.downloaded.load(Ordering::SeqCst) > 0);
    if !resumed {
        // 核心体验：点下载立刻开始下。先用链接里的粗略文件名建任务、单段流式开下，
        // 探测在后台同时跑，准确文件名/大小/是否支持分段逐步补全到界面。
        let rough_name = task.name.lock().unwrap().clone();
        // 保存目录：任务指定 > 跟随上次位置 > 分类目录 > 下载目录
        let explicit = task.save_dir.lock().unwrap().clone();
        let dir = settings.resolve_save_dir(&rough_name, explicit.as_deref());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            *task.error.lock().unwrap() = Some(format!("建不了下载文件夹：{e}"));
            *task.state.lock().unwrap() = TaskState::Error;
            return;
        }
        remember_last_save_dir(&dir);
        // 有断点续传记录时走旧路：先探测核对大小再续，避免乐观开下冲掉已有进度
        let candidate = dir.join(&rough_name);
        if sidecar_path(&candidate).exists() && part_path(&candidate).exists() {
            if !resume_from_sidecar(task, &settings, &dir) {
                return;
            }
        } else if let Target::Skip(existing) = resolve_target(&dir, &rough_name, &task.url, None, &settings.file_exists) {
            // 文件已存在且设置为跳过：直接标完成，不重复下
            let len = std::fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
            task.total.store(len, Ordering::SeqCst);
            task.downloaded.store(len, Ordering::SeqCst);
            *task.path.lock().unwrap() = Some(existing.clone());
            *task.notice.lock().unwrap() = Some("文件已存在，按设置跳过下载。".into());
            task.finished_at.store(now_unix(), Ordering::SeqCst);
            *task.state.lock().unwrap() = TaskState::Done;
            maybe_hash_check(task, &existing);
            return;
        } else {
            let path = match resolve_target(&dir, &rough_name, &task.url, None, &settings.file_exists) {
                Target::Path(p) => p,
                Target::Skip(p) => p, // 上面已处理 skip，这里不会到
            };
            *task.path.lock().unwrap() = Some(path.clone());
            *task.segments.lock().unwrap() = vec![Arc::new(Segment {
                start: 0,
                end: AtomicU64::new(u64::MAX),
                done: AtomicU64::new(0),
                active: AtomicBool::new(false),
            })];
            task.segments_created.store(1, Ordering::SeqCst);
            let _ = std::fs::File::create(part_path(&path));
            // 后台探测补全：准确文件名、总大小、Range 支持；确认可分段就动态切分加速
            let t2 = task.clone();
            let threads = settings.threads;
            std::thread::spawn(move || enrich_from_probe(&t2, threads));
        }
    }
    *task.state.lock().unwrap() = TaskState::Downloading;
    *task.error.lock().unwrap() = None;
    let path = task.path.lock().unwrap().clone().unwrap();
    let part = part_path(&path);
    if resumed && !part.exists() {
        // 临时文件没了（被清掉）：进度作废，从头下但保留任务记录
        for sg in task.segments.lock().unwrap().iter() { sg.done.store(0, Ordering::SeqCst); }
        task.downloaded.store(0, Ordering::SeqCst);
        let _ = std::fs::File::create(&part);
        if task.range_mode.load(Ordering::SeqCst) {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&part) {
                let _ = f.set_len(task.total.load(Ordering::SeqCst));
            }
        }
    }
    if task.segments.lock().unwrap().is_empty() {
        *task.segments.lock().unwrap() = vec![Arc::new(Segment {
            start: 0, end: AtomicU64::new(u64::MAX),
            done: AtomicU64::new(task.downloaded.load(Ordering::SeqCst)),
            active: AtomicBool::new(false),
        })];
    }

    // sidecar 定期保存（断电/关程序也能续）
    let saver_stop = Arc::new(AtomicBool::new(false));
    let saver_task = task.clone();
    let saver_stop2 = saver_stop.clone();
    let saver = std::thread::spawn(move || {
        while !saver_stop2.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(2));
            if saver_task.range_mode.load(Ordering::SeqCst) && !saver_stop2.load(Ordering::SeqCst) {
                save_sidecar(&saver_task);
            }
        }
    });

    // 先起 1 个 worker 立刻开下；探测确认可分段后由 enrich 线程补起其余 worker
    let mut handles = Vec::new();
    {
        let task = task.clone();
        let part = part.clone();
        handles.push(std::thread::spawn(move || http_worker(&task, &part)));
    }
    // 等探测结论（最多等 worker 结束）：若已切分段模式，补齐 worker 数
    loop {
        std::thread::sleep(Duration::from_millis(150));
        if task.range_mode.load(Ordering::SeqCst) && handles.len() < settings.threads {
            while handles.len() < settings.threads {
                let task = task.clone();
                let part = part.clone();
                handles.push(std::thread::spawn(move || http_worker(&task, &part)));
            }
        }
        if handles.iter().all(|h| h.is_finished()) {
            break;
        }
    }
    for h in handles {
        let _ = h.join();
    }
    saver_stop.store(true, Ordering::SeqCst);
    let _ = saver.join();

    if task.cancelled.load(Ordering::SeqCst) {
        return;
    }
    if task.paused.load(Ordering::SeqCst) {
        if task.range_mode.load(Ordering::SeqCst) {
            save_sidecar(task);
        }
        *task.state.lock().unwrap() = TaskState::Paused;
        return;
    }
    let total = task.total.load(Ordering::SeqCst);
    let downloaded = task.downloaded.load(Ordering::SeqCst);
    if total == 0 || downloaded >= total {
        // 完成：按探测补全的准确文件名改名（与粗略名不同时）
        let settings_now = current_settings();
        let mut final_path = path.clone();
        let mut skip_existing: Option<PathBuf> = None;
        if let Some(fname) = task.final_name.lock().unwrap().clone() {
            if fname != rough_name_of(&path) {
                // 准确文件名出来后重新匹配分类，类别变了文件进对应目录；
                // 任务指定目录/跟随上次位置时不挪窝，就留在当前目录改名
                let explicit = task.save_dir.lock().unwrap().clone();
                let dir = if explicit.is_some() || settings_now.follow_last_dir {
                    path.parent().map(|p| p.to_path_buf()).unwrap_or_default()
                } else if settings_now.classify {
                    let d = settings_now.category_dir(&settings_now.match_category(&fname));
                    let _ = std::fs::create_dir_all(&d);
                    d
                } else {
                    path.parent().map(|p| p.to_path_buf()).unwrap_or_default()
                };
                let tot = task.total.load(Ordering::SeqCst);
                match resolve_target(&dir, &fname, &task.url, if tot > 0 { Some(tot) } else { None }, &settings_now.file_exists) {
                    Target::Path(p) => final_path = p,
                    Target::Skip(p) => skip_existing = Some(p),
                }
                *task.name.lock().unwrap() = fname;
            }
        }
        if let Some(existing) = skip_existing {
            // 准确名对应的文件已存在且设置跳过：保留已有文件，删掉刚下的临时文件
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(sidecar_path(&path));
            let len = std::fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
            task.total.store(len, Ordering::SeqCst);
            task.downloaded.store(len, Ordering::SeqCst);
            *task.path.lock().unwrap() = Some(existing.clone());
            *task.notice.lock().unwrap() = Some("文件已存在，按设置跳过下载。".into());
            task.finished_at.store(now_unix(), Ordering::SeqCst);
            *task.state.lock().unwrap() = TaskState::Done;
            maybe_hash_check(task, &existing);
            return;
        }
        // overwrite：目标已存在先删（Windows 上 rename 不能覆盖已有文件）
        if settings_now.file_exists == "overwrite" && final_path != part && final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        match std::fs::rename(&part, &final_path) {
            Ok(()) => {
                let _ = std::fs::remove_file(sidecar_path(&path));
                *task.path.lock().unwrap() = Some(final_path.clone());
                if let Some(parent) = final_path.parent() {
                    remember_last_save_dir(parent);
                }
                task.finished_at.store(now_unix(), Ordering::SeqCst);
                *task.state.lock().unwrap() = TaskState::Done;
                maybe_hash_check(task, &final_path);
            }
            Err(e) => {
                *task.error.lock().unwrap() = Some(format!("下载完了但改名失败：{e}，文件在 {}", part.display()));
                *task.state.lock().unwrap() = TaskState::Error;
            }
        }
    } else if task.error.lock().unwrap().is_none() {
        *task.error.lock().unwrap() = Some("下载中断了，点继续可以断点续传。".into());
        *task.state.lock().unwrap() = TaskState::Error;
    } else {
        *task.state.lock().unwrap() = TaskState::Error;
    }
}

fn rough_name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 后台探测补全：不阻塞已开始的下载。确认支持 Range 时把剩余部分动态切段。
fn enrich_from_probe(task: &Arc<HttpTask>, threads: usize) {
    let p = match probe(&task.url, &task.headers) {
        Ok(p) => p,
        Err(_) => return, // 探测失败不打扰正在下的任务，单段下完即可
    };
    if task.cancelled.load(Ordering::SeqCst) {
        return;
    }
    *task.final_name.lock().unwrap() = Some(p.filename.clone());
    if *task.state.lock().unwrap() == TaskState::Downloading {
        *task.name.lock().unwrap() = p.filename.clone();
    }
    if let Some(total) = p.total {
        task.total.store(total, Ordering::SeqCst);
    }
    match (p.total, p.range_ok) {
        (Some(total), true) if total > MIN_SPLIT => {
            // 把初始单段的剩余部分切成多段，worker 随即并行加速
            let mut segs = task.segments.lock().unwrap();
            if segs.len() == 1 && segs[0].start == 0 {
                let done = segs[0].done.load(Ordering::SeqCst);
                if done < total {
                    let n = initial_segments(total, threads).max(2);
                    let seg_size = total.div_ceil(n as u64);
                    let first_end = (done + seg_size).min(total);
                    segs[0].end.store(first_end, Ordering::SeqCst);
                    let mut start = first_end;
                    while start < total {
                        let end = (start + seg_size).min(total);
                        segs.push(Arc::new(Segment {
                            start,
                            end: AtomicU64::new(end),
                            done: AtomicU64::new(0),
                            active: AtomicBool::new(false),
                        }));
                        start = end;
                    }
                    task.segments_created.store(segs.len(), Ordering::SeqCst);
                    drop(segs);
                    // 预分配到总大小（已写部分不受影响）
                    if let Some(path) = task.path.lock().unwrap().clone() {
                        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(part_path(&path)) {
                            let _ = f.set_len(total);
                        }
                    }
                    task.range_mode.store(true, Ordering::SeqCst);
                }
            }
        }
        _ => {
            if task.total.load(Ordering::SeqCst) > 0 || !p.range_ok {
                *task.notice.lock().unwrap() = Some(
                    "这个服务器不支持多段/断点续传（常见于网盘直链限速），只能单段下，慢是服务器限制，不是下载器的问题。".into(),
                );
            }
        }
    }
}

/// 有 sidecar 时的恢复路径：探测核对后按记录续下。返回 false 表示已报错停下。
fn resume_from_sidecar(task: &Arc<HttpTask>, settings: &Settings, dir: &Path) -> bool {
    let p = match probe(&task.url, &task.headers) {
        Ok(p) => p,
        Err(e) => {
            *task.error.lock().unwrap() = Some(e);
            *task.state.lock().unwrap() = TaskState::Error;
            return false;
        }
    };
    *task.name.lock().unwrap() = p.filename.clone();
    *task.final_name.lock().unwrap() = Some(p.filename.clone());
    let candidate = dir.join(&p.filename);
    if let (Some(total), Ok(text)) = (p.total, std::fs::read_to_string(sidecar_path(&candidate))) {
        if let Ok(sc) = serde_json::from_str::<Sidecar>(&text) {
            if sc.url == task.url && sc.total == total && part_path(&candidate).exists() {
                task.total.store(total, Ordering::SeqCst);
                let segs: Vec<Arc<Segment>> = sc
                    .segments
                    .iter()
                    .map(|&(start, end, done)| Arc::new(Segment { start, end: AtomicU64::new(end), done: AtomicU64::new(done), active: AtomicBool::new(false) }))
                    .collect();
                task.downloaded.store(segs.iter().map(|s| s.done.load(Ordering::SeqCst)).sum(), Ordering::SeqCst);
                task.segments_created.store(segs.len(), Ordering::SeqCst);
                *task.segments.lock().unwrap() = segs;
                *task.path.lock().unwrap() = Some(candidate);
                task.range_mode.store(true, Ordering::SeqCst);
                return true;
            }
        }
    }
    // 记录对不上：当新任务乐观开下（文件已存在三档照样生效）
    let path = match resolve_target(dir, &p.filename, &task.url, p.total, &settings.file_exists) {
        Target::Path(pth) => pth,
        Target::Skip(existing) => {
            let len = std::fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
            task.total.store(len, Ordering::SeqCst);
            task.downloaded.store(len, Ordering::SeqCst);
            *task.path.lock().unwrap() = Some(existing.clone());
            *task.notice.lock().unwrap() = Some("文件已存在，按设置跳过下载。".into());
            task.finished_at.store(now_unix(), Ordering::SeqCst);
            *task.state.lock().unwrap() = TaskState::Done;
            maybe_hash_check(task, &existing);
            return false;
        }
    };
    if let Some(total) = p.total {
        task.total.store(total, Ordering::SeqCst);
    }
    *task.path.lock().unwrap() = Some(path.clone());
    *task.segments.lock().unwrap() = vec![Arc::new(Segment {
        start: 0,
        end: AtomicU64::new(p.total.unwrap_or(u64::MAX)),
        done: AtomicU64::new(0),
        active: AtomicBool::new(false),
    })];
    task.segments_created.store(1, Ordering::SeqCst);
    let _ = std::fs::File::create(part_path(&path));
    if p.range_ok && p.total.map(|t| t > MIN_SPLIT).unwrap_or(false) {
        let t2 = task.clone();
        let threads = settings.threads;
        std::thread::spawn(move || enrich_from_probe(&t2, threads));
    }
    true
}

/// 找一段来下：先找没人下的；没有就把剩余最大的一段切一半（work stealing）。
fn claim_segment(task: &HttpTask) -> Option<Arc<Segment>> {
    let mut segs = task.segments.lock().unwrap();
    for s in segs.iter() {
        if s.remaining() > 0 && !s.active.load(Ordering::SeqCst) {
            s.active.store(true, Ordering::SeqCst);
            return Some(s.clone());
        }
    }
    // 动态切分：剩余最大且超过阈值的一段，从中间切开
    let mut best: Option<Arc<Segment>> = None;
    let mut best_rem = MIN_SPLIT;
    for s in segs.iter() {
        let rem = s.remaining();
        if rem > best_rem {
            best_rem = rem;
            best = Some(s.clone());
        }
    }
    if let Some(s) = best {
        let cur_end = s.end.load(Ordering::SeqCst);
        let pos = s.start + s.done.load(Ordering::SeqCst);
        let split = pos + (cur_end - pos) / 2;
        if split > pos && split < cur_end {
            s.end.store(split, Ordering::SeqCst);
            let new_seg = Arc::new(Segment {
                start: split,
                end: AtomicU64::new(cur_end),
                done: AtomicU64::new(0),
                active: AtomicBool::new(true),
            });
            segs.push(new_seg.clone());
            task.segments_created.fetch_add(1, Ordering::SeqCst);
            return Some(new_seg);
        }
    }
    None
}

fn http_worker(task: &Arc<HttpTask>, part: &Path) {
    let file = match std::fs::OpenOptions::new().write(true).open(part) {
        Ok(f) => f,
        Err(e) => {
            *task.error.lock().unwrap() = Some(format!("打不开临时文件：{e}"));
            return;
        }
    };
    loop {
        if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst) || task.failed.load(Ordering::SeqCst) {
            return;
        }
        let seg = match claim_segment(task) {
            Some(s) => s,
            None => {
                // 没段可下：要么全下完了，要么都在别人手里且太小不值得切
                let all_done = task.segments.lock().unwrap().iter().all(|s| s.remaining() == 0);
                if all_done {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let ok = download_segment(task, &file, &seg);
        seg.active.store(false, Ordering::SeqCst);
        if !ok {
            task.failed.store(true, Ordering::SeqCst);
            return; // 出错已记录，整任务停下等用户继续（自动重试在段内做过）
        }
    }
}

/// 段重试等待：基础间隔×连续失败次数，封顶 60 秒；间隔设 0 立刻重试。
fn retry_delay_secs(interval_secs: u64, attempt: u32) -> u64 {
    interval_secs.saturating_mul(attempt as u64).min(60)
}
fn retry_sleep(attempt: u32) {
    let secs = retry_delay_secs(current_settings().retry_interval_secs, attempt);
    if secs > 0 {
        std::thread::sleep(Duration::from_secs(secs));
    }
}

/// 只要还在真正下进数据，之前的“连接中断重试中”就是过期提示，立刻清掉，
/// 不要一边下得好好的还挂着红字吓人。
fn note_progress(task: &HttpTask) {
    *task.last_progress.lock().unwrap() = Instant::now();
    task.auto_retry_count.store(0, Ordering::SeqCst);
    task.next_retry_at.store(0, Ordering::SeqCst);
    let mut err = task.error.lock().unwrap();
    if err.as_deref().map(|e| e.contains("正在自动重试")).unwrap_or(false) {
        *err = None;
    }
}

fn download_segment(task: &Arc<HttpTask>, file: &std::fs::File, seg: &Segment) -> bool {
    let range_mode = task.range_mode.load(Ordering::SeqCst);
    let max_retry = current_settings().retry_count;
    let mut attempt = 0;
    loop {
        if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst) {
            return true;
        }
        let pos = seg.start + seg.done.load(Ordering::SeqCst);
        let end = seg.end.load(Ordering::SeqCst);
        if pos >= end {
            return true;
        }
        let primary_ua = current_settings().ua_string();
        let ua_owned;
        let ua: &str = if attempt % 2 == 0 {
            &primary_ua
        } else if primary_ua == UA_ALT {
            UA_BROWSER
        } else {
            ua_owned = UA_ALT.to_string();
            &ua_owned
        };
        let ag = agent();
        let mut req = ag.get(&task.url).header("User-Agent", ua).header("Accept-Encoding", "identity");
        if range_mode {
            req = req.header("Range", format!("bytes={}-{}", pos, end - 1));
        } else if pos > 0 {
            req = req.header("Range", format!("bytes={}-", pos));
        }
        for (k, v) in &task.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        match req.call() {
            Ok(mut resp) => {
                let status = resp.status().as_u16();
                if range_mode && status == 200 {
                    // 服务器中途不认 Range 了，降级报错提示手动处理
                    *task.error.lock().unwrap() = Some("服务器不支持分段下载（返回整文件），已停止避免下坏。点继续将重试，或复制链接在浏览器里下。".into());
                    return false;
                }
                if status >= 400 {
                    attempt += 1;
                    if attempt > max_retry {
                        *task.error.lock().unwrap() = Some(format!("服务器返回 {status}，重试 {max_retry} 次仍失败。链接可能过期，可复制链接手动重新添加。"));
                        return false;
                    }
                    retry_sleep(attempt);
                    continue;
                }
                let mut reader = resp.body_mut().as_reader();
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst) {
                        return true;
                    }
                    let cur_pos = seg.start + seg.done.load(Ordering::SeqCst);
                    let cur_end = seg.end.load(Ordering::SeqCst);
                    if cur_pos >= cur_end {
                        return true;
                    }
                    let want = ((cur_end - cur_pos) as usize).min(buf.len());
                    match reader.read(&mut buf[..want]) {
                        Ok(0) => break, // 连接结束，外层判断是否下完
                        Ok(n) => {
                            let n = n.min((seg.end.load(Ordering::SeqCst).saturating_sub(cur_pos)) as usize);
                            if n == 0 { return true; }
                            if write_at(file, &buf[..n], cur_pos).is_err() {
                                *task.error.lock().unwrap() = Some("写文件失败，磁盘可能满了。".into());
                                return false;
                            }
                            seg.done.fetch_add(n as u64, Ordering::SeqCst);
                            task.downloaded.fetch_add(n as u64, Ordering::SeqCst);
                            rate_limit_task(task, n as u64);
                            attempt = 0; // 有进展就不算连续失败，之前的断连不累积
                            note_progress(task);
                            if !range_mode && task.total.load(Ordering::SeqCst) == 0 {
                                // 不知道总大小时 total 跟着涨，进度显示已下量
                            }
                        }
                        Err(e) => { *task.error.lock().unwrap() = Some(format!("连接中断（{e}），正在自动重试…")); break; }
                    }
                }
                if seg.remaining() == 0 {
                    return true;
                }
                if !range_mode {
                    // 单段模式连接结束即视为下完（总大小未知时）
                    if task.total.load(Ordering::SeqCst) == 0 {
                        task.total.store(task.downloaded.load(Ordering::SeqCst), Ordering::SeqCst);
                        seg.end.store(task.downloaded.load(Ordering::SeqCst), Ordering::SeqCst);
                        return true;
                    }
                }
                attempt += 1;
                if attempt > max_retry {
                    *task.error.lock().unwrap() = Some(format!("连接多次中断，已自动重试 {max_retry} 次。点继续可以断点续传。"));
                    return false;
                }
                retry_sleep(attempt);
            }
            Err(e) => {
                attempt += 1;
                if attempt > max_retry {
                    *task.error.lock().unwrap() = Some(friendly_http_error(&e));
                    return false;
                }
                retry_sleep(attempt);
            }
        }
    }
}

#[cfg(unix)]
fn write_at(file: &std::fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}
#[cfg(windows)]
fn write_at(file: &std::fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    file.seek_write(buf, offset).map(|_| ())
}

// ---------- SHA-256（自写实现，不加依赖，安卓交叉编译零负担） ----------
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];
impl Sha256 {
    fn new() -> Self {
        Sha256 {
            state: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }
    fn compress(state: &mut [u32; 8], block: &[u8]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) =
            (state[0], state[1], state[2], state[3], state[4], state[5], state[6], state[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            Self::compress(&mut self.state, &data[..64]);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }
    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        // 直接拼长度块（不能再走 update，会改 total_len 且可能多压一轮）
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);
        let mut out = [0u8; 32];
        for (i, s) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&s.to_be_bytes());
        }
        out
    }
}
#[cfg(test)]
fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
/// hash_check 开时下完自动算哈希（后台线程，不拖完成状态）；算完存任务并落盘，详情下发。
fn maybe_hash_check(task: &Arc<HttpTask>, path: &Path) {
    if !current_settings().hash_check {
        return;
    }
    compute_hash_async(task.clone(), path.to_path_buf());
}
fn compute_hash_async(task: Arc<HttpTask>, path: PathBuf) {
    std::thread::spawn(move || {
        if let Ok(hex) = sha256_file(&path) {
            *task.hash_sha256.lock().unwrap() = Some(hex);
            save_tasks();
        }
    });
}

// ---------- 种子/磁力（librqbit，借鉴 qBittorrent 的做种信息展示） ----------
pub fn add_torrent(url: String) -> u64 {
    add_torrent_opts(url, AddOptions::default())
}
pub fn add_torrent_opts(url: String, opts: AddOptions) -> u64 {
    let app = app();
    let id = app.next_id.fetch_add(1, Ordering::SeqCst);
    let scheduled = opts.is_scheduled();
    let (state, error) = if !current_settings().bt_enabled {
        (TaskState::Error, Some("种子/磁力功能已在设置里关闭，去「种子与磁力」打开后再添加。".into()))
    } else if scheduled {
        (TaskState::Scheduled, None)
    } else {
        (TaskState::Probing, None)
    };
    let task = Arc::new(TorrentTask {
        url: url.clone(),
        name: Mutex::new(magnet_name(&url).unwrap_or_else(|| "种子任务".into())),
        handle: Mutex::new(None),
        state: Mutex::new(state),
        error: Mutex::new(error),
        cached_downloaded: AtomicU64::new(0),
        cached_total: AtomicU64::new(0),
        clock: ActiveClock::new(0),
        finished_at: AtomicU64::new(0),
        seed_stopped: AtomicBool::new(false),
        save_dir: Mutex::new(opts.save_dir.clone()),
        speed_limit_kbps: AtomicU64::new(opts.speed_limit_kbps),
        scheduled_at: AtomicU64::new(if scheduled { opts.scheduled_at } else { 0 }),
        auto_retry_count: AtomicU32::new(0),
        next_retry_at: AtomicU64::new(0),
    });
    app.tasks.lock().unwrap().push(Arc::new(TaskEntry { id, kind: TaskKind::Torrent(task.clone()) }));
    save_tasks();
    if state == TaskState::Probing {
        start_torrent(task);
    }
    id
}

fn start_torrent(task: Arc<TorrentTask>) {
    let app = app();
    if !current_settings().bt_enabled {
        task.clock.stop();
        *task.error.lock().unwrap() = Some("种子/磁力功能已在设置里关闭，去「种子与磁力」打开后再继续。".into());
        *task.state.lock().unwrap() = TaskState::Error;
        save_tasks();
        return;
    }
    let url = task.url.clone();
    task.seed_stopped.store(false, Ordering::SeqCst);
    task.clock.start();
    *task.state.lock().unwrap() = TaskState::Probing;
    *task.error.lock().unwrap() = None;
    let settings = app.settings.lock().unwrap().clone();
    let app2 = app.clone();
    app.runtime.spawn(async move {
        let app = app2;
        let session = {
            let existing = app.torrent_session.lock().unwrap().clone();
            match existing {
                Some(s) => s,
                None => {
                    let dir = PathBuf::from(&settings.download_dir);
                    let _ = std::fs::create_dir_all(&dir);
                    // DHT/额外 Tracker/限速在建会话时定；限速之后可运行时改，
                    // DHT 与 Tracker 改了要重启应用（新会话）才生效，界面上会写明。
                    let trackers: std::collections::HashSet<url::Url> = settings.bt_trackers
                        .lines().map(|l| l.trim()).filter(|l| !l.is_empty())
                        .filter_map(|l| url::Url::parse(l).ok()).collect();
                    let opts = librqbit::SessionOptions {
                        disable_dht: !settings.bt_dht,
                        trackers,
                        ratelimits: librqbit::limits::LimitsConfig {
                            upload_bps: kbps_to_bps(settings.bt_upload_limit_kbps),
                            download_bps: kbps_to_bps(settings.speed_limit_kbps),
                        },
                        ..Default::default()
                    };
                    match librqbit::Session::new_with_opts(dir, opts).await {
                        Ok(s) => {
                            *app.torrent_session.lock().unwrap() = Some(s.clone());
                            s
                        }
                        Err(e) => {
                            task.clock.stop();
                            *task.error.lock().unwrap() = Some(format!("种子引擎启动失败：{e}"));
                            *task.state.lock().unwrap() = TaskState::Error;
                            return;
                        }
                    }
                }
            }
        };
        // .torrent 文件链接：先用直链引擎同款方式把种子文件下下来再喂给引擎
        let add = if url.starts_with("magnet:") {
            librqbit::AddTorrent::from_url(url.clone())
        } else {
            match fetch_bytes(&url) {
                Ok(bytes) => librqbit::AddTorrent::from_bytes(bytes),
                Err(e) => {
                    task.clock.stop();
                    *task.error.lock().unwrap() = Some(format!("种子文件下载失败：{e}"));
                    *task.state.lock().unwrap() = TaskState::Error;
                    return;
                }
            }
        };
        // 落盘目录：任务指定 > 跟随上次位置 > 分类命中（或“其他”设了自定义目录）> 引擎默认目录。
        // 种子没有文件名扩展名可判时不硬塞“其他”子文件夹。
        let explicit = task.save_dir.lock().unwrap().clone();
        let output_folder = if let Some(d) = explicit.as_deref().map(|d| d.trim()).filter(|d| !d.is_empty()) {
            let _ = std::fs::create_dir_all(d);
            Some(d.to_string())
        } else if settings.follow_last_dir && !settings.last_save_dir.trim().is_empty() {
            let _ = std::fs::create_dir_all(settings.last_save_dir.trim());
            Some(settings.last_save_dir.trim().to_string())
        } else if settings.classify {
            let name = task.name.lock().unwrap().clone();
            let cat = settings.match_category_opt(&name)
                .or_else(|| settings.categories.iter().find(|c| c.name == "其他" && !c.dir.trim().is_empty()).cloned());
            match cat {
                Some(cat) => {
                    let d = settings.category_dir(&cat);
                    let _ = std::fs::create_dir_all(&d);
                    Some(d.to_string_lossy().into_owned())
                }
                None => None,
            }
        } else { None };
        match &output_folder {
            Some(d) => remember_last_save_dir(Path::new(d)),
            None => remember_last_save_dir(Path::new(&settings.download_dir)),
        }
        // overwrite 必须 true：librqbit 靠它允许在已有文件上校验续下，
        // file_exists 的 rename/skip 对种子不适用（引擎自己校验已有分片），不做假生效。
        // 单任务限速经 ratelimits 入引擎生效（librqbit 运行时无改单种子限速的接口，
        // 改了要暂停后重新入引擎/下次启动才生效）；全局限速在会话层同时生效。
        let opts = librqbit::AddTorrentOptions {
            overwrite: true,
            output_folder,
            ratelimits: librqbit::limits::LimitsConfig {
                upload_bps: None,
                download_bps: kbps_to_bps(task.speed_limit_kbps.load(Ordering::SeqCst)),
            },
            ..Default::default()
        };
        match session.add_torrent(add, Some(opts)).await {
            Ok(resp) => {
                if let Some(handle) = resp.into_handle() {
                    if let Some(n) = handle.name() {
                        *task.name.lock().unwrap() = n;
                    }
                    *task.handle.lock().unwrap() = Some(handle);
                    *task.state.lock().unwrap() = TaskState::Downloading;
                }
            }
            Err(e) => {
                task.clock.stop();
                *task.error.lock().unwrap() = Some(format!("添加种子失败：{e}。磁力链接可能没人做种，元数据拿不到。"));
                *task.state.lock().unwrap() = TaskState::Error;
            }
        }
        save_tasks();
    });
}

fn kbps_to_bps(kbps: u64) -> Option<std::num::NonZeroU32> {
    if kbps == 0 { None } else { std::num::NonZeroU32::new((kbps.saturating_mul(1024)).min(u32::MAX as u64) as u32) }
}

/// 做种策略监控：下完后按设置决定继续做种还是停。
/// 分享率 = 已上传/总大小；做种时长从完成时刻算。任一达到上限就停做种（任务记录保留）。
fn seed_policy_tick() {
    let settings = current_settings();
    let app = app();
    let torrents: Vec<Arc<TorrentTask>> = app.tasks.lock().unwrap().iter().filter_map(|e| match &e.kind {
        TaskKind::Torrent(t) => Some(t.clone()),
        _ => None,
    }).collect();
    for t in torrents {
        let handle = t.handle.lock().unwrap().clone();
        let Some(h) = handle else { continue };
        let stats = h.stats();
        if !stats.finished {
            if stats.progress_bytes > 0 {
                t.auto_retry_count.store(0, Ordering::SeqCst);
                t.next_retry_at.store(0, Ordering::SeqCst);
            }
            continue;
        }
        // 刚下完：结算用时、记完成时刻
        if *t.state.lock().unwrap() == TaskState::Downloading {
            t.clock.stop();
            if t.finished_at.load(Ordering::SeqCst) == 0 {
                t.finished_at.store(now_unix(), Ordering::SeqCst);
            }
            *t.state.lock().unwrap() = TaskState::Done;
            save_tasks();
        }
        if t.seed_stopped.load(Ordering::SeqCst) {
            continue;
        }
        let ratio_hit = settings.bt_seed_ratio_x100 > 0 && stats.total_bytes > 0
            && stats.uploaded_bytes.saturating_mul(100) >= stats.total_bytes.saturating_mul(settings.bt_seed_ratio_x100);
        let finished_at = t.finished_at.load(Ordering::SeqCst);
        let time_hit = settings.bt_seed_time_mins > 0 && finished_at > 0
            && now_unix().saturating_sub(finished_at) >= settings.bt_seed_time_mins * 60;
        if !settings.bt_seed_enabled || ratio_hit || time_hit {
            t.seed_stopped.store(true, Ordering::SeqCst);
            if let Some(session) = app.torrent_session.lock().unwrap().clone() {
                let h2 = h.clone();
                app.runtime.spawn(async move {
                    let _ = session.pause(&h2).await;
                });
            }
        }
    }
}

/// 已完成记录自动清理：超过保留天数的 done 记录删掉（文件保留）。
fn auto_clean_done() {
    let days = current_settings().auto_clean_done_days;
    if days == 0 {
        return;
    }
    let cutoff = now_unix().saturating_sub(days * 86400);
    let app = app();
    let before = app.tasks.lock().unwrap().len();
    app.tasks.lock().unwrap().retain(|e| {
        let (state, finished_at) = match &e.kind {
            TaskKind::Http(t) => (*t.state.lock().unwrap(), t.finished_at.load(Ordering::SeqCst)),
            TaskKind::Torrent(t) => (*t.state.lock().unwrap(), t.finished_at.load(Ordering::SeqCst)),
        };
        !(state == TaskState::Done && finished_at > 0 && finished_at < cutoff)
    });
    if app.tasks.lock().unwrap().len() != before {
        save_tasks();
    }
}

/// 定时下载到点启动（后台 tick 每几秒查一次，持久化在任务记录里，重启不丢）。
fn scheduled_tick() {
    let now = now_unix();
    let due: Vec<u64> = app().tasks.lock().unwrap().iter().filter_map(|e| {
        let (state, at) = match &e.kind {
            TaskKind::Http(t) => (*t.state.lock().unwrap(), t.scheduled_at.load(Ordering::SeqCst)),
            TaskKind::Torrent(t) => (*t.state.lock().unwrap(), t.scheduled_at.load(Ordering::SeqCst)),
        };
        (state == TaskState::Scheduled && at > 0 && at <= now).then_some(e.id)
    }).collect();
    let had_due = !due.is_empty();
    for id in due {
        // 到点清定时标记后正常启动（排队上限照常生效）
        if let Some(entry) = find_task(id) {
            match &entry.kind {
                TaskKind::Http(t) => {
                    t.scheduled_at.store(0, Ordering::SeqCst);
                    *t.state.lock().unwrap() = TaskState::Paused;
                }
                TaskKind::Torrent(t) => {
                    t.scheduled_at.store(0, Ordering::SeqCst);
                    *t.state.lock().unwrap() = TaskState::Paused;
                }
            }
        }
        resume_task_inner(id, false);
    }
    if had_due {
        save_tasks();
    }
}

const MAX_AUTO_RETRY: u32 = 12;
/// 断网自动重试退避：第 n 次等 base×2^n 秒（base 至少 15 秒），封顶 15 分钟。
fn auto_retry_delay_secs(count: u32, retry_interval_secs: u64) -> u64 {
    let base = retry_interval_secs.max(15);
    base.saturating_mul(1u64 << count.min(6)).min(900)
}
/// 永久性失败（重试也没用）不自动重试：403/404、功能关闭、格式不对、磁盘问题等。
/// 429（限流）算临时问题，可以重试。
fn is_permanent_error(msg: &str) -> bool {
    if msg.contains("429") {
        return false;
    }
    ["403", "404", "文件不存在", "文件不在了", "已在设置里关闭", "格式不对",
     "建不了下载文件夹", "磁盘可能满", "改名失败", "打不开临时文件", "服务器返回 4"]
        .iter().any(|k| msg.contains(k))
}
/// 断网自动恢复：失败任务按退避定时探活，网络恢复（探测成功）自动继续，
/// 探测仍失败就再等下一轮；最多 MAX_AUTO_RETRY 次，有数据进展或手动继续清零。
/// 种子没法探活，按同样退避直接重新入引擎尝试。
fn network_retry_tick() {
    let settings = current_settings();
    if !settings.network_auto_retry {
        return;
    }
    let now = now_unix();
    let entries: Vec<Arc<TaskEntry>> = app().tasks.lock().unwrap().clone();
    for entry in entries {
        let (state, error, count, next) = match &entry.kind {
            TaskKind::Http(t) => (*t.state.lock().unwrap(), t.error.lock().unwrap().clone(),
                t.auto_retry_count.load(Ordering::SeqCst), t.next_retry_at.load(Ordering::SeqCst)),
            TaskKind::Torrent(t) => (*t.state.lock().unwrap(), t.error.lock().unwrap().clone(),
                t.auto_retry_count.load(Ordering::SeqCst), t.next_retry_at.load(Ordering::SeqCst)),
        };
        if state != TaskState::Error || count >= MAX_AUTO_RETRY {
            continue;
        }
        if error.as_deref().map(is_permanent_error).unwrap_or(false) {
            continue;
        }
        let set_next = |at: u64| match &entry.kind {
            TaskKind::Http(t) => t.next_retry_at.store(at, Ordering::SeqCst),
            TaskKind::Torrent(t) => t.next_retry_at.store(at, Ordering::SeqCst),
        };
        if next == 0 {
            set_next(now + auto_retry_delay_secs(count, settings.retry_interval_secs));
            continue;
        }
        if now < next {
            continue;
        }
        // 占位防 tick 重入重复探活
        set_next(now + 3600);
        let bump = |entry: &TaskEntry| match &entry.kind {
            TaskKind::Http(t) => t.auto_retry_count.fetch_add(1, Ordering::SeqCst) + 1,
            TaskKind::Torrent(t) => t.auto_retry_count.fetch_add(1, Ordering::SeqCst) + 1,
        };
        match &entry.kind {
            TaskKind::Http(t) => {
                let (id, url, headers) = (entry.id, t.url.clone(), t.headers.clone());
                let entry2 = entry.clone();
                std::thread::spawn(move || {
                    let new_count = bump(&entry2);
                    if probe(&url, &headers).is_ok() {
                        // 网络恢复了：自动继续（计数保留，防反复断网无限重试；有进展会清零）
                        if let TaskKind::Http(t) = &entry2.kind {
                            t.next_retry_at.store(0, Ordering::SeqCst);
                        }
                        resume_task_inner(id, false);
                    } else if let TaskKind::Http(t) = &entry2.kind {
                        let interval = current_settings().retry_interval_secs;
                        t.next_retry_at.store(now_unix() + auto_retry_delay_secs(new_count, interval), Ordering::SeqCst);
                    }
                    save_tasks();
                });
            }
            TaskKind::Torrent(_) => {
                let new_count = bump(&entry);
                set_next(now + auto_retry_delay_secs(new_count, settings.retry_interval_secs));
                resume_task_inner(entry.id, false);
                save_tasks();
            }
        }
    }
}

fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    let ag = agent();
    let mut resp = ag.get(url).header("User-Agent", current_settings().ua_string().as_str()).call().map_err(|e| friendly_http_error(&e))?;
    resp.body_mut().read_to_vec().map_err(|e| e.to_string())
}

fn magnet_name(url: &str) -> Option<String> {
    for part in url.split(['?', '&']) {
        if let Some(v) = part.strip_prefix("dn=") {
            return Some(percent_decode(v));
        }
    }
    None
}

pub fn is_torrent_link(url: &str) -> bool {
    url.starts_with("magnet:") || url.to_lowercase().split(['?', '#']).next().map(|p| p.ends_with(".torrent")).unwrap_or(false)
}
/// 严格校验下载链接：null/空/乱填一律不算，免得建出 download.bin 空任务。
pub fn valid_download_link(text: &str) -> bool {
    let t = text.trim();
    if t.len() < 10 || t.len() > 4096 || t.contains(char::is_whitespace) || t.eq_ignore_ascii_case("null") {
        return false;
    }
    if let Some(rest) = t.strip_prefix("magnet:?") {
        // 磁力必须带 info-hash，否则下不了
        return rest.split('&').any(|kv| {
            kv.strip_prefix("xt=urn:btih:").map(|h| h.len() >= 32 && h.chars().all(|c| c.is_ascii_alphanumeric())).unwrap_or(false)
        });
    }
    let rest = match t.strip_prefix("https://").or_else(|| t.strip_prefix("http://")) {
        Some(r) => r,
        None => return false,
    };
    // 主机名：取 / ? # 前一段，去掉端口和用户信息，必须像域名或 IP
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = hostport.rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("");
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    if host == "localhost" {
        return true;
    }
    if !host.contains('.') || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return false;
    }
    // IP 地址（四段数字）也算合法主机
    if host.split('.').count() == 4 && host.split('.').all(|o| !o.is_empty() && o.chars().all(|c| c.is_ascii_digit())) {
        return true;
    }
    host.rsplit('.').next().map(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())).unwrap_or(false)
}
pub fn looks_like_download_link(text: &str) -> bool {
    valid_download_link(text)
}

// ---------- 剪贴板识别（借鉴 IDM/Motrix，只认链接样子，隐私优先） ----------
#[cfg(not(target_os = "android"))]
fn clipboard_thread() {
    let app = app();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if !app.settings.lock().unwrap().clipboard_watch {
            continue;
        }
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if let Ok(text) = cb.get_text() {
                report_clipboard(&text);
            }
        }
    }
}
/// 免打扰剪贴板：直接建任务并记住这条链接，剪贴板里还是它时不再重复建。
/// 种子功能关闭时不偷偷建失败任务，只给一条原因提示。
fn silent_add_clipboard(link: &str) {
    let app = app();
    if is_torrent_link(link) && !current_settings().bt_enabled {
        *app.clipboard_notice.lock().unwrap() = Some(
            "剪贴板里是种子/磁力链接，但种子功能已在设置里关闭，没有自动添加。".into(),
        );
        app.clipboard_dismissed.lock().unwrap().insert(link.to_string());
        return;
    }
    // 建成或真重复都记住，避免每秒重复尝试；不弹窗、不留 pending
    let _ = add_link(link, Vec::new(), AddOptions::default());
    app.clipboard_dismissed.lock().unwrap().insert(link.to_string());
    *app.clipboard_pending.lock().unwrap() = None;
}

pub fn report_clipboard(text: &str) {
    let app = app();
    if !app.settings.lock().unwrap().clipboard_watch {
        return;
    }
    let t = text.trim().to_string();
    // 只处理像链接尝试的内容，普通复制文本不打扰
    let looks_attempt = t.starts_with("http://") || t.starts_with("https://")
        || t.starts_with("magnet:") || t.contains("://");
    if !looks_attempt {
        return;
    }
    // 只认最新一条：新内容进来，旧的待提示/原因/在途探测全部作废
    let gen = app.clipboard_gen.fetch_add(1, Ordering::SeqCst) + 1;
    *app.clipboard_pending.lock().unwrap() = None;
    *app.clipboard_notice.lock().unwrap() = None;
    if app.clipboard_dismissed.lock().unwrap().contains(&t) {
        *app.clipboard_seen.lock().unwrap() = t;
        return;
    }
    {
        let mut seen = app.clipboard_seen.lock().unwrap();
        if *seen == t {
            return;
        }
        *seen = t.clone();
    }
    if !valid_download_link(&t) {
        let reason = if t.starts_with("magnet:") {
            "剪贴板里的磁力链接格式不对：缺少有效的 info-hash（xt=urn:btih:…），下不了。复制完整的磁力链接再试。"
        } else if !(t.starts_with("http://") || t.starts_with("https://")) {
            "剪贴板里的链接协议不支持：只支持 http/https 直链和磁力链接。"
        } else {
            "剪贴板里的链接格式不对：主机名不像有效域名/IP，可能复制时少了一截。下不了，重新复制完整链接再试。"
        };
        *app.clipboard_notice.lock().unwrap() = Some(reason.to_string());
        return;
    }
    // 自定义监视扩展名：不在列表里的直链直接忽略，不探测不打扰（磁力不受限）
    if !current_settings().clipboard_link_allowed(&t) {
        return;
    }
    if t.starts_with("magnet:?") {
        // 磁力没法预先探测有没有人做种，格式对就提示添加；免打扰则直接建任务
        if current_settings().silent_download {
            silent_add_clipboard(&t);
        } else {
            *app.clipboard_pending.lock().unwrap() = Some(t);
        }
        return;
    }
    // http 直链：先探测能不能下，能下才提示添加，不能下把具体原因告诉用户
    std::thread::spawn(move || {
        let result = probe(&t, &[]);
        let app = crate::app();
        if app.clipboard_gen.load(Ordering::SeqCst) != gen {
            return; // 已有更新的剪贴板内容，这条作废
        }
        match result {
            Ok(p) if p.content_type.contains("text/html") => {
                *app.clipboard_notice.lock().unwrap() = Some(
                    "剪贴板里的链接打开是网页、不是文件，下不了。需要文件直链，或在浏览器里找到真正的下载链接再复制。".into(),
                );
            }
            Ok(p) if p.total.is_none() && !p.range_ok => {
                *app.clipboard_notice.lock().unwrap() = Some(
                    "剪贴板里的链接服务器不给文件大小也不支持断点续传（可能是流媒体/直播流），下不了。".into(),
                );
            }
            Ok(_) => {
                if current_settings().silent_download {
                    // 免打扰：探测确认能下就直接建任务，不弹窗
                    silent_add_clipboard(&t);
                } else {
                    *app.clipboard_pending.lock().unwrap() = Some(t);
                }
            }
            Err(e) => {
                *app.clipboard_notice.lock().unwrap() = Some(format!("剪贴板里的链接下不了：{e}"));
            }
        }
    });
}

// ---------- 批量导入 / 备份 ----------
/// 解析多行链接列表：每行一条，容忍行首序号/符号和链接前后夹文字，
/// 空行和 # 注释行跳过；只提取 http/https/magnet 链接本身。
fn parse_import_links(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let start = ["https://", "http://", "magnet:?"].iter()
            .filter_map(|p| line.find(p)).min();
        if let Some(s) = start {
            let rest = &line[s..];
            let end = rest.find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '<' || c == '>')
                .unwrap_or(rest.len());
            let link = rest[..end].trim_end_matches(['。', '，', ',', ';', '；']);
            if !link.is_empty() {
                out.push(link.to_string());
            }
        }
    }
    out
}

/// 备份文件格式：{app, version, exported_at, settings, tasks}。
fn make_backup(settings: &Settings, tasks: &[SavedTask]) -> serde_json::Value {
    serde_json::json!({
        "app": "BlankDown",
        "version": 1,
        "exported_at": now_unix(),
        "settings": serde_json::to_value(settings).unwrap_or(serde_json::json!({})),
        "tasks": serde_json::to_value(tasks).unwrap_or(serde_json::json!([])),
    })
}
fn parse_backup(v: &serde_json::Value) -> Result<(Option<Settings>, Vec<SavedTask>), String> {
    // 容忍外面再包一层 {"backup": {...}}
    let root = if v.get("backup").is_some() { &v["backup"] } else { v };
    let settings = match root.get("settings") {
        Some(s) if !s.is_null() => {
            let mut parsed: Settings = serde_json::from_value(s.clone())
                .map_err(|e| format!("备份里的设置解析不了：{e}"))?;
            parsed.normalize();
            Some(parsed)
        }
        _ => None,
    };
    let tasks: Vec<SavedTask> = match root.get("tasks") {
        Some(t) if !t.is_null() => serde_json::from_value(t.clone())
            .map_err(|e| format!("备份里的任务列表解析不了：{e}"))?,
        _ => Vec::new(),
    };
    if settings.is_none() && tasks.is_empty() {
        return Err("这不像 BlankDown 的备份文件（没有 settings 也没有 tasks）。".into());
    }
    Ok((settings, tasks))
}
/// 导入备份：设置整体替换（下载目录建不了则保留本机现目录）；
/// 任务默认合并（同链接已存在跳过），replace=true 时先清掉现有任务记录（文件保留）。
/// 导入的下载中任务恢复为已暂停，定时任务保持定时。返回 (导入数, 跳过数)。
fn import_backup(v: &serde_json::Value, replace: bool) -> Result<(usize, usize), String> {
    let (settings, tasks) = parse_backup(v)?;
    let app = app();
    if let Some(mut s) = settings {
        let current = current_settings();
        if s.download_dir.trim().is_empty() || std::fs::create_dir_all(s.download_dir.trim()).is_err() {
            s.download_dir = current.download_dir.clone();
        }
        if !s.last_save_dir.trim().is_empty() && std::fs::create_dir_all(s.last_save_dir.trim()).is_err() {
            s.last_save_dir = String::new();
        }
        s.normalize();
        save_settings(&s);
        *app.settings.lock().unwrap() = s;
    }
    if replace {
        let old: Vec<Arc<TaskEntry>> = std::mem::take(&mut *app.tasks.lock().unwrap());
        for e in old {
            match &e.kind {
                TaskKind::Http(t) => {
                    t.clock.stop();
                    t.cancelled.store(true, Ordering::SeqCst);
                    t.paused.store(true, Ordering::SeqCst);
                }
                TaskKind::Torrent(t) => {
                    t.clock.stop();
                    if let (Some(session), Some(handle)) = (app.torrent_session.lock().unwrap().clone(), t.handle.lock().unwrap().clone()) {
                        let tid = handle.id();
                        app.runtime.spawn(async move {
                            let _ = session.delete(tid.into(), false).await;
                        });
                    }
                }
            }
        }
    }
    let existing_urls: std::collections::HashSet<String> = app.tasks.lock().unwrap().iter().map(|e| match &e.kind {
        TaskKind::Http(t) => t.url.clone(),
        TaskKind::Torrent(t) => t.url.clone(),
    }).collect();
    let (mut imported, mut skipped) = (0usize, 0usize);
    for st in tasks {
        if !valid_download_link(&st.url) || existing_urls.contains(&st.url) {
            skipped += 1;
            continue;
        }
        let id = app.next_id.fetch_add(1, Ordering::SeqCst);
        app.tasks.lock().unwrap().push(entry_from_saved(st, Some(id)));
        imported += 1;
    }
    save_tasks();
    Ok((imported, skipped))
}

// ---------- 任务操作 ----------
fn find_task(id: u64) -> Option<Arc<TaskEntry>> {
    app().tasks.lock().unwrap().iter().find(|t| t.id == id).cloned()
}

fn pause_task(id: u64) {
    pause_task_inner(id);
    save_tasks();
    promote_queued();
}
fn pause_task_inner(id: u64) {
    if let Some(entry) = find_task(id) {
        match &entry.kind {
            TaskKind::Http(t) => {
                if *t.state.lock().unwrap() == TaskState::Done {
                    return;
                }
                t.clock.stop(); // 暂停立刻停表，之后多久都不计
                t.paused.store(true, Ordering::SeqCst);
                if !t.running.load(Ordering::SeqCst) {
                    *t.state.lock().unwrap() = TaskState::Paused;
                }
            }
            TaskKind::Torrent(t) => {
                if *t.state.lock().unwrap() == TaskState::Done {
                    return;
                }
                t.clock.stop();
                let app = app();
                if let (Some(session), Some(handle)) = (app.torrent_session.lock().unwrap().clone(), t.handle.lock().unwrap().clone()) {
                    app.runtime.spawn(async move {
                        let _ = session.pause(&handle).await;
                    });
                }
                *t.state.lock().unwrap() = TaskState::Paused;
            }
        }
    }
}
fn resume_task(id: u64) {
    resume_task_inner(id, true);
}
/// manual=true 是用户手动继续：清定时、清断网自动重试计数；
/// 自动重试/定时到点走 manual=false，计数由调用方管理。
fn resume_task_inner(id: u64, manual: bool) {
    if let Some(entry) = find_task(id) {
        match &entry.kind {
            TaskKind::Http(t) => {
                let state = *t.state.lock().unwrap();
                if matches!(state, TaskState::Done | TaskState::Downloading | TaskState::Probing) {
                    return;
                }
                if manual {
                    t.scheduled_at.store(0, Ordering::SeqCst);
                    t.auto_retry_count.store(0, Ordering::SeqCst);
                    t.next_retry_at.store(0, Ordering::SeqCst);
                }
                spawn_http(t.clone());
            }
            TaskKind::Torrent(t) => {
                let state = *t.state.lock().unwrap();
                if matches!(state, TaskState::Done | TaskState::Downloading | TaskState::Probing) {
                    return;
                }
                if manual {
                    t.scheduled_at.store(0, Ordering::SeqCst);
                    t.auto_retry_count.store(0, Ordering::SeqCst);
                    t.next_retry_at.store(0, Ordering::SeqCst);
                }
                if t.handle.lock().unwrap().is_none() {
                    start_torrent(t.clone()); // 重启恢复的种子重新入引擎
                } else {
                    let app = app();
                    if let (Some(session), Some(handle)) = (app.torrent_session.lock().unwrap().clone(), t.handle.lock().unwrap().clone()) {
                        app.runtime.spawn(async move {
                            let _ = session.unpause(&handle).await;
                        });
                    }
                    t.seed_stopped.store(false, Ordering::SeqCst);
                    t.clock.start();
                    *t.state.lock().unwrap() = TaskState::Downloading;
                }
            }
        }
    }
}
/// 全部暂停：下载中/探测中/排队/定时的都停（定时任务暂停后不再自动开始，手动继续才下）。
fn pause_all_tasks() -> usize {
    let ids: Vec<u64> = app().tasks.lock().unwrap().iter().filter_map(|e| {
        let state = match &e.kind {
            TaskKind::Http(t) => *t.state.lock().unwrap(),
            TaskKind::Torrent(t) => *t.state.lock().unwrap(),
        };
        matches!(state, TaskState::Downloading | TaskState::Probing | TaskState::Queued | TaskState::Scheduled)
            .then_some(e.id)
    }).collect();
    for id in &ids {
        pause_task_inner(*id);
    }
    save_tasks();
    ids.len()
}
/// 全部继续：已暂停和失败的都继续；定时的尊重原定时间不提前，已完成的不动。
fn resume_all_tasks() -> usize {
    let ids: Vec<u64> = app().tasks.lock().unwrap().iter().filter_map(|e| {
        let state = match &e.kind {
            TaskKind::Http(t) => *t.state.lock().unwrap(),
            TaskKind::Torrent(t) => *t.state.lock().unwrap(),
        };
        matches!(state, TaskState::Paused | TaskState::Error).then_some(e.id)
    }).collect();
    for id in &ids {
        resume_task_inner(*id, true);
    }
    save_tasks();
    ids.len()
}
/// 给任务设定时：at 为未来 unix 秒则停下等到点自动开始；at=0 或已过则立刻开始。
/// 已完成/正在下的任务不接受定时，返回 false。
fn schedule_task(id: u64, at: u64) -> bool {
    let Some(entry) = find_task(id) else { return false };
    let state = match &entry.kind {
        TaskKind::Http(t) => *t.state.lock().unwrap(),
        TaskKind::Torrent(t) => *t.state.lock().unwrap(),
    };
    if matches!(state, TaskState::Done | TaskState::Downloading | TaskState::Probing) {
        return false;
    }
    if at <= now_unix() {
        resume_task_inner(id, true);
        save_tasks();
        return true;
    }
    match &entry.kind {
        TaskKind::Http(t) => {
            t.scheduled_at.store(at, Ordering::SeqCst);
            t.clock.stop();
            t.paused.store(true, Ordering::SeqCst);
            *t.state.lock().unwrap() = TaskState::Scheduled;
        }
        TaskKind::Torrent(t) => {
            t.scheduled_at.store(at, Ordering::SeqCst);
            pause_task_inner(id); // 先停引擎再标定时（pause 会把状态写成 Paused，下面覆盖）
            *t.state.lock().unwrap() = TaskState::Scheduled;
        }
    }
    save_tasks();
    promote_queued();
    true
}
/// 单任务限速：直链立刻生效；种子下次入引擎生效（librqbit 运行时无接口）。
fn set_task_speed_limit(id: u64, kbps: u64) -> bool {
    let Some(entry) = find_task(id) else { return false };
    match &entry.kind {
        TaskKind::Http(t) => t.speed_limit_kbps.store(kbps, Ordering::SeqCst),
        TaskKind::Torrent(t) => t.speed_limit_kbps.store(kbps, Ordering::SeqCst),
    }
    save_tasks();
    true
}

/// 重命名任务：改显示名；直链已完成且文件在，同步改磁盘文件名（同名冲突拒绝）。
fn rename_task(id: u64, new_name: &str) -> bool {
    let name = sanitize_filename(new_name.trim());
    if name.is_empty() || name == "download" && new_name.trim().is_empty() { return false; }
    let Some(entry) = find_task(id) else { return false };
    match &entry.kind {
        TaskKind::Http(t) => {
            if *t.state.lock().unwrap() == TaskState::Done {
                let mut path = t.path.lock().unwrap();
                if let Some(old) = path.clone() {
                    if old.exists() {
                        let target = old.with_file_name(&name);
                        if target != old {
                            if target.exists() { return false; }
                            if std::fs::rename(&old, &target).is_err() { return false; }
                            *path = Some(target);
                        }
                    }
                }
            }
            *t.name.lock().unwrap() = name;
        }
        TaskKind::Torrent(t) => { *t.name.lock().unwrap() = name; }
    }
    save_tasks();
    true
}
/// 手动算完成哈希（直链已完成任务）：后台算，算完详情下发 hash_sha256。
fn compute_task_hash(id: u64) -> bool {
    let Some(entry) = find_task(id) else { return false };
    match &entry.kind {
        TaskKind::Http(t) => {
            if *t.state.lock().unwrap() != TaskState::Done {
                return false;
            }
            match t.path.lock().unwrap().clone() {
                Some(p) if p.exists() => {
                    compute_hash_async(t.clone(), p);
                    true
                }
                _ => false,
            }
        }
        TaskKind::Torrent(_) => false, // 种子多文件没有单一文件哈希，不造假
    }
}
fn delete_task(id: u64) { delete_task_opts(id, false) }
fn delete_task_opts(id: u64, delete_file: bool) {
    let app = app();
    let entry = find_task(id);
    app.tasks.lock().unwrap().retain(|t| t.id != id);
    if let Some(entry) = entry {
        match &entry.kind {
            TaskKind::Http(t) => {
                t.clock.stop();
                t.cancelled.store(true, Ordering::SeqCst);
                t.paused.store(true, Ordering::SeqCst);
                if let Some(path) = t.path.lock().unwrap().clone() {
                    if *t.state.lock().unwrap() != TaskState::Done {
                        let _ = std::fs::remove_file(part_path(&path));
                        let _ = std::fs::remove_file(sidecar_path(&path));
                    } else if delete_file {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
            TaskKind::Torrent(t) => {
                if let (Some(session), Some(handle)) = (app.torrent_session.lock().unwrap().clone(), t.handle.lock().unwrap().clone()) {
                    let tid = handle.id();
                    app.runtime.spawn(async move {
                        let _ = session.delete(tid.into(), delete_file).await;
                    });
                }
            }
        }
    }
    save_tasks();
    promote_queued();
}

fn task_json(entry: &TaskEntry) -> serde_json::Value {
    match &entry.kind {
        TaskKind::Http(t) => {
            let downloaded = t.downloaded.load(Ordering::SeqCst);
            let total = t.total.load(Ordering::SeqCst);
            let state = *t.state.lock().unwrap();
            // 下载中且最近 3 秒有数据进来：重试红字是过期的，不下发给界面
            let recent_progress = t.last_progress.lock().unwrap().elapsed() < Duration::from_secs(3);
            let shown_error = {
                let err = t.error.lock().unwrap().clone();
                match err {
                    Some(e) if state == TaskState::Downloading && recent_progress && e.contains("正在自动重试") => None,
                    other => other,
                }
            };
            let speed = {
                let mut s = t.speed_sample.lock().unwrap();
                let now = Instant::now();
                let dt = now.duration_since(s.0).as_secs_f64();
                if dt >= 0.5 {
                    s.2 = (downloaded.saturating_sub(s.1)) as f64 / dt;
                    s.0 = now;
                    s.1 = downloaded;
                }
                if state == TaskState::Downloading { s.2 } else { 0.0 }
            };
            serde_json::json!({
                "id": entry.id, "kind": "http", "url": t.url,
                "name": t.name.lock().unwrap().clone(),
                "state": state.as_str(),
                "downloaded": downloaded, "total": total,
                "speed": speed,
                "eta": if speed > 0.0 && total > downloaded { ((total - downloaded) as f64 / speed) as u64 } else { 0 },
                "segments": t.segments_created.load(Ordering::SeqCst),
                "url": t.url,
                "seg_detail": t.segments.lock().unwrap().iter().map(|sg| serde_json::json!({
                    "start": sg.start,
                    "end": sg.end.load(Ordering::SeqCst),
                    "done": sg.done.load(Ordering::SeqCst),
                    "active": sg.active.load(Ordering::SeqCst),
                })).collect::<Vec<_>>(),
                "error": shown_error,
                "notice": t.notice.lock().unwrap().clone(),
                "path": t.path.lock().unwrap().as_ref().map(|p| p.to_string_lossy().into_owned()),
                "elapsed_sec": t.clock.elapsed_secs(),
                "category": current_settings().match_category(&t.name.lock().unwrap()).name,
                "finished_at": t.finished_at.load(Ordering::SeqCst),
                "save_dir": t.save_dir.lock().unwrap().clone(),
                "speed_limit_kbps": t.speed_limit_kbps.load(Ordering::SeqCst),
                "scheduled_at": t.scheduled_at.load(Ordering::SeqCst),
                "hash_sha256": t.hash_sha256.lock().unwrap().clone(),
                "auto_retry_count": t.auto_retry_count.load(Ordering::SeqCst),
                "next_retry_at": t.next_retry_at.load(Ordering::SeqCst),
            })
        }
        TaskKind::Torrent(t) => {
            let handle = t.handle.lock().unwrap().clone();
            let (mut downloaded, mut total, mut speed, mut up_speed, mut uploaded, mut finished) =
                (t.cached_downloaded.load(Ordering::SeqCst), t.cached_total.load(Ordering::SeqCst), 0f64, 0f64, 0u64, false);
            let mut state = *t.state.lock().unwrap();
            if let Some(h) = &handle {
                if let Some(n) = h.name() {
                    *t.name.lock().unwrap() = n;
                }
                let stats = h.stats();
                downloaded = stats.progress_bytes;
                total = stats.total_bytes;
                uploaded = stats.uploaded_bytes;
                finished = stats.finished;
                if let Some(live) = &stats.live {
                    speed = live.download_speed.mbps * 1024.0 * 1024.0;
                    up_speed = live.upload_speed.mbps * 1024.0 * 1024.0;
                }
                if finished && state == TaskState::Downloading {
                    t.clock.stop();
                    if t.finished_at.load(Ordering::SeqCst) == 0 {
                        t.finished_at.store(now_unix(), Ordering::SeqCst);
                    }
                    state = TaskState::Done;
                    *t.state.lock().unwrap() = TaskState::Done;
                }
            }
            serde_json::json!({
                "id": entry.id, "kind": "torrent", "url": t.url,
                "name": t.name.lock().unwrap().clone(),
                "state": state.as_str(),
                "downloaded": downloaded, "total": total,
                "speed": speed, "up_speed": up_speed, "uploaded": uploaded,
                "eta": if speed > 0.0 && total > downloaded { ((total - downloaded) as f64 / speed) as u64 } else { 0 },
                "url": t.url,
                "uploaded": uploaded,
                "error": t.error.lock().unwrap().clone(),
                "notice": if finished && !t.seed_stopped.load(Ordering::SeqCst) {
                    Some("下完了，正在做种（上传分享）。不想做种可以暂停或删除任务。".to_string())
                } else if finished {
                    Some("下完了，已按做种设置停止做种。".to_string())
                } else { None },
                "elapsed_sec": t.clock.elapsed_secs(),
                "category": current_settings().match_category(&t.name.lock().unwrap()).name,
                "finished_at": t.finished_at.load(Ordering::SeqCst),
                "seeding": finished && !t.seed_stopped.load(Ordering::SeqCst),
                "save_dir": t.save_dir.lock().unwrap().clone(),
                "speed_limit_kbps": t.speed_limit_kbps.load(Ordering::SeqCst),
                "scheduled_at": t.scheduled_at.load(Ordering::SeqCst),
                "hash_sha256": serde_json::Value::Null,
                "auto_retry_count": t.auto_retry_count.load(Ordering::SeqCst),
                "next_retry_at": t.next_retry_at.load(Ordering::SeqCst),
            })
        }
    }
}

// ---------- 本地网页界面服务 ----------
const UI_HTML: &str = include_str!("../ui/ui.html");

fn json_response(v: serde_json::Value) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_vec(&v).unwrap_or_default();
    tiny_http::Response::from_data(body)
        .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap())
        .with_header(tiny_http::Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap())
}

fn read_body(req: &mut tiny_http::Request) -> serde_json::Value {
    let mut s = String::new();
    let _ = req.as_reader().read_to_string(&mut s);
    serde_json::from_str(&s).unwrap_or(serde_json::json!({}))
}
fn parse_headers(body: &serde_json::Value) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    if let Some(h) = body["headers"].as_object() {
        for (k, v) in h {
            if let Some(v) = v.as_str() {
                headers.push((k.clone(), v.to_string()));
            }
        }
    }
    headers
}
fn parse_add_options(body: &serde_json::Value) -> AddOptions {
    AddOptions {
        save_dir: body["save_dir"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        speed_limit_kbps: body["speed_limit_kbps"].as_u64().unwrap_or(0),
        scheduled_at: body["scheduled_at"].as_u64().unwrap_or(0),
    }
}

fn handle_request(mut req: tiny_http::Request) {
    let app = app();
    let url = req.url().to_string();
    let method = req.method().as_str().to_string();
    let path = url.split('?').next().unwrap_or("/").to_string();
    if method == "OPTIONS" {
        let _ = req.respond(
            tiny_http::Response::empty(204)
                .with_header(tiny_http::Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap())
                .with_header(tiny_http::Header::from_bytes(&b"Access-Control-Allow-Methods"[..], &b"GET,POST,OPTIONS"[..]).unwrap())
                .with_header(tiny_http::Header::from_bytes(&b"Access-Control-Allow-Headers"[..], &b"Content-Type"[..]).unwrap()),
        );
        return;
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/") => {
            let _ = req.respond(
                tiny_http::Response::from_string(UI_HTML)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap()),
            );
        }
        ("GET", "/api/tasks") => {
            let tasks: Vec<_> = app.tasks.lock().unwrap().iter().map(|t| task_json(t)).collect();
            let _ = req.respond(json_response(serde_json::json!({ "tasks": tasks })));
        }
        ("POST", "/api/add") => {
            // body: {url, headers?, save_dir?, speed_limit_kbps?, scheduled_at?}
            let body = read_body(&mut req);
            let link = body["url"].as_str().unwrap_or("").trim().to_string();
            let headers = parse_headers(&body);
            let opts = parse_add_options(&body);
            match add_link(&link, headers, opts) {
                Ok(id) => {
                    let _ = req.respond(json_response(serde_json::json!({"ok": true, "id": id})));
                }
                Err(e) => {
                    let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e})));
                }
            }
        }
        ("POST", "/api/import") => {
            // 导入链接列表：body {text: "多行链接"} 或 {urls: [...] }，可带 save_dir/speed_limit_kbps/scheduled_at 统一选项
            let body = read_body(&mut req);
            let links: Vec<String> = if let Some(text) = body["text"].as_str() {
                parse_import_links(text)
            } else if let Some(arr) = body["urls"].as_array() {
                arr.iter().filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty()).collect()
            } else {
                Vec::new()
            };
            let opts = parse_add_options(&body);
            let mut added: Vec<u64> = Vec::new();
            let mut skipped: Vec<serde_json::Value> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for link in links {
                if !seen.insert(link.clone()) {
                    skipped.push(serde_json::json!({"url": link, "error": "导入列表里重复了。"}));
                    continue;
                }
                match add_link(&link, Vec::new(), opts.clone()) {
                    Ok(id) => added.push(id),
                    Err(e) => skipped.push(serde_json::json!({"url": link, "error": e})),
                }
            }
            let _ = req.respond(json_response(serde_json::json!({
                "ok": true, "added": added, "skipped": skipped,
            })));
        }
        ("GET", "/api/backup/export") => {
            let backup = make_backup(&current_settings(), &snapshot_saved_tasks());
            let _ = req.respond(json_response(backup));
        }
        ("POST", "/api/backup/import") => {
            // body: 备份 JSON 本身，或 {backup: {...}, mode: "merge"|"replace"}
            let body = read_body(&mut req);
            let replace = body["mode"].as_str() == Some("replace");
            match import_backup(&body, replace) {
                Ok((imported, skipped)) => {
                    let _ = req.respond(json_response(serde_json::json!({
                        "ok": true, "imported": imported, "skipped": skipped,
                    })));
                }
                Err(e) => {
                    let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e})));
                }
            }
        }
        ("POST", "/api/tasks/pause-all") => {
            let n = pause_all_tasks();
            let _ = req.respond(json_response(serde_json::json!({"ok": true, "count": n})));
        }
        ("POST", "/api/tasks/resume-all") => {
            let n = resume_all_tasks();
            let _ = req.respond(json_response(serde_json::json!({"ok": true, "count": n})));
        }
        ("POST", "/api/probe") => {
            // 浏览器扩展智能接管：先探测，能下才接管
            let body = read_body(&mut req);
            let link = body["url"].as_str().unwrap_or("").trim().to_string();
            let mut headers: Vec<(String, String)> = Vec::new();
            if let Some(h) = body["headers"].as_object() {
                for (k, v) in h {
                    if let Some(v) = v.as_str() {
                        headers.push((k.clone(), v.to_string()));
                    }
                }
            }
            let (take, reason) = judge_takeover(&link, &headers);
            let _ = req.respond(json_response(serde_json::json!({"take": take, "reason": reason})));
        }
        ("GET", "/api/settings") => {
            let s = app.settings.lock().unwrap().clone();
            let _ = req.respond(json_response(serde_json::to_value(s).unwrap()));
        }
        ("POST", "/api/settings") => {
            let body = read_body(&mut req);
            let mut err: Option<String> = None;
            {
                let mut s = app.settings.lock().unwrap();
                if let Some(v) = body["threads"].as_u64() { s.threads = v as usize; }
                if let Some(v) = body["classify"].as_bool() { s.classify = v; }
                if let Some(v) = body["clipboard_watch"].as_bool() { s.clipboard_watch = v; }
                if let Some(v) = body["max_concurrent"].as_u64() { s.max_concurrent = v as usize; }
                if let Some(v) = body["speed_limit_kbps"].as_u64() { s.speed_limit_kbps = v; }
                if let Some(v) = body["connect_timeout_secs"].as_u64() { s.connect_timeout_secs = v; }
                if let Some(v) = body["retry_count"].as_u64() { s.retry_count = v as u32; }
                if let Some(v) = body["notify_on_complete"].as_bool() { s.notify_on_complete = v; }
                if let Some(v) = body["file_exists"].as_str() { s.file_exists = v.to_string(); }
                if let Some(v) = body["user_agent"].as_str() { s.user_agent = v.to_string(); }
                if let Some(v) = body["user_agent_custom"].as_str() { s.user_agent_custom = v.chars().take(300).collect(); }
                if let Some(v) = body["notify_progress"].as_bool() { s.notify_progress = v; }
                if let Some(v) = body["notify_on_error"].as_bool() { s.notify_on_error = v; }
                if let Some(v) = body["keep_awake"].as_bool() { s.keep_awake = v; }
                if let Some(v) = body["resume_on_start"].as_bool() { s.resume_on_start = v; }
                if let Some(v) = body["auto_clean_done_days"].as_u64() { s.auto_clean_done_days = v.min(3650); }
                if let Some(v) = body["bt_enabled"].as_bool() { s.bt_enabled = v; }
                if let Some(v) = body["bt_dht"].as_bool() { s.bt_dht = v; }
                if let Some(v) = body["bt_seed_enabled"].as_bool() { s.bt_seed_enabled = v; }
                if let Some(v) = body["bt_seed_ratio_x100"].as_u64() { s.bt_seed_ratio_x100 = v; }
                if let Some(v) = body["bt_seed_time_mins"].as_u64() { s.bt_seed_time_mins = v; }
                if let Some(v) = body["bt_upload_limit_kbps"].as_u64() { s.bt_upload_limit_kbps = v; }
                if let Some(v) = body["bt_trackers"].as_str() { s.bt_trackers = v.chars().take(8000).collect(); }
                if let Some(v) = body["retry_interval_secs"].as_u64() { s.retry_interval_secs = v; }
                if let Some(v) = body["follow_last_dir"].as_bool() { s.follow_last_dir = v; }
                if let Some(v) = body["last_save_dir"].as_str() { s.last_save_dir = v.trim().to_string(); }
                if let Some(v) = body["silent_download"].as_bool() { s.silent_download = v; }
                if let Some(v) = body["hash_check"].as_bool() { s.hash_check = v; }
                if let Some(v) = body["wifi_only"].as_bool() { s.wifi_only = v; }
                if let Some(v) = body["low_battery_stop"].as_bool() { s.low_battery_stop = v; }
                if let Some(v) = body["network_auto_retry"].as_bool() { s.network_auto_retry = v; }
                // clipboard_extensions 接受数组或逗号分隔字符串
                if let Some(arr) = body["clipboard_extensions"].as_array() {
                    s.clipboard_extensions = arr.iter().filter_map(|e| e.as_str().map(|x| x.to_string())).collect();
                } else if let Some(v) = body["clipboard_extensions"].as_str() {
                    s.clipboard_extensions = v.split([',', '，', ' ', ';']).map(|x| x.to_string()).collect();
                }
                if let Some(arr) = body["categories"].as_array() {
                    let mut cats: Vec<Category> = Vec::new();
                    for item in arr {
                        let name = item["name"].as_str().unwrap_or("").trim().to_string();
                        if name.is_empty() {
                            err = Some("分类名不能为空，没保存。".into());
                            break;
                        }
                        let extensions = item["extensions"].as_array()
                            .map(|a| a.iter().filter_map(|e| e.as_str().map(|x| x.to_string())).collect())
                            .unwrap_or_default();
                        cats.push(Category {
                            name,
                            extensions,
                            dir: item["dir"].as_str().unwrap_or("").trim().to_string(),
                        });
                    }
                    if err.is_none() {
                        if cats.is_empty() {
                            err = Some("至少保留一个分类，没保存。".into());
                        } else {
                            s.categories = cats;
                        }
                    }
                }
                if let Some(v) = body["proxy_url"].as_str() {
                    let v = v.trim().to_string();
                    if v.is_empty() || ureq::Proxy::new(&v).is_ok() {
                        s.proxy_url = v;
                    } else {
                        err = Some("代理地址格式不对，要像 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080，没保存。".into());
                    }
                }
                if let Some(v) = body["download_dir"].as_str() {
                    let v = v.trim().to_string();
                    if !v.is_empty() {
                        match std::fs::create_dir_all(&v) {
                            Ok(()) => s.download_dir = v,
                            Err(e) => err = Some(format!("这个下载目录建不了：{e}，没保存。")),
                        }
                    }
                }
                s.normalize();
                save_settings(&s);
            }
            // 种子上传/全局下载限速运行时改（会话已建时）
            if let Some(session) = app.torrent_session.lock().unwrap().clone() {
                let cs = current_settings();
                session.ratelimits.set_upload_bps(kbps_to_bps(cs.bt_upload_limit_kbps));
                session.ratelimits.set_download_bps(kbps_to_bps(cs.speed_limit_kbps));
            }
            auto_clean_done();
            promote_queued(); // 并发上限调大时排队的立刻接上
            let _ = req.respond(json_response(match err {
                Some(e) => serde_json::json!({"ok": false, "error": e}),
                None => serde_json::json!({"ok": true}),
            }));
        }
        ("POST", "/api/tasks/clear-done") => {
            // 只清记录，文件保留；body {"include_error":true} 连失败记录一起清
            let body = read_body(&mut req);
            let include_error = body["include_error"].as_bool().unwrap_or(false);
            let before = app.tasks.lock().unwrap().len();
            app.tasks.lock().unwrap().retain(|e| {
                let state = match &e.kind {
                    TaskKind::Http(t) => *t.state.lock().unwrap(),
                    TaskKind::Torrent(t) => *t.state.lock().unwrap(),
                };
                state != TaskState::Done && !(include_error && state == TaskState::Error)
            });
            let removed = before - app.tasks.lock().unwrap().len();
            save_tasks();
            let _ = req.respond(json_response(serde_json::json!({"ok": true, "removed": removed})));
        }
        ("POST", "/api/categories/create-dirs") => {
            let cs = current_settings();
            let mut created: Vec<String> = Vec::new();
            let mut failed: Vec<String> = Vec::new();
            for cat in &cs.categories {
                let d = cs.category_dir(cat);
                match std::fs::create_dir_all(&d) {
                    Ok(()) => created.push(d.to_string_lossy().into_owned()),
                    Err(e) => failed.push(format!("{}：{e}", cat.name)),
                }
            }
            let _ = req.respond(json_response(serde_json::json!({
                "ok": failed.is_empty(), "created": created, "failed": failed,
            })));
        }
        ("GET", "/api/clipboard") => {
            let pending = app.clipboard_pending.lock().unwrap().clone();
            let notice = app.clipboard_notice.lock().unwrap().clone();
            let _ = req.respond(json_response(serde_json::json!({"pending": pending, "notice": notice})));
        }
        ("POST", "/api/clipboard/dismiss") => {
            // 忽略/添加后记住这条内容，剪贴板里还是它时不再反复弹
            if let Some(p) = app.clipboard_pending.lock().unwrap().take() {
                app.clipboard_dismissed.lock().unwrap().insert(p);
            }
            *app.clipboard_notice.lock().unwrap() = None;
            let seen = app.clipboard_seen.lock().unwrap().clone();
            if !seen.is_empty() {
                app.clipboard_dismissed.lock().unwrap().insert(seen);
            }
            let _ = req.respond(json_response(serde_json::json!({"ok": true})));
        }
        ("POST", "/api/clipboard/report") => {
            // 安卓端由 Java 层监听剪贴板后上报
            let body = read_body(&mut req);
            if let Some(t) = body["text"].as_str() {
                report_clipboard(t);
            }
            let _ = req.respond(json_response(serde_json::json!({"ok": true})));
        }
        _ => {
            // /api/task/{id}/{pause|resume|delete}
            let parts: Vec<&str> = path.split('/').collect();
            if method == "POST" && parts.len() == 5 && parts[1] == "api" && parts[2] == "task" {
                if let Ok(id) = parts[3].parse::<u64>() {
                    let mut ok = true;
                    match parts[4] {
                        "pause" => pause_task(id),
                        "resume" => resume_task(id),
                        "delete" => {
                            let body = read_body(&mut req);
                            delete_task_opts(id, body["delete_file"].as_bool().unwrap_or(false));
                        }
                        "speed-limit" => {
                            let body = read_body(&mut req);
                            ok = set_task_speed_limit(id, body["speed_limit_kbps"].as_u64().unwrap_or(0));
                        }
                        "schedule" => {
                            let body = read_body(&mut req);
                            ok = schedule_task(id, body["scheduled_at"].as_u64().unwrap_or(0));
                        }
                        "rename" => {
                            let body = read_body(&mut req);
                            let n = body["name"].as_str().or_else(|| body["new_name"].as_str()).unwrap_or("");
                            ok = rename_task(id, n);
                        }
                        "hash" => {
                            ok = compute_task_hash(id);
                        }
                        _ => { ok = false; }
                    }
                    let _ = req.respond(json_response(serde_json::json!({"ok": ok})));
                    return;
                }
            }
            let _ = req.respond(tiny_http::Response::empty(404));
        }
    }
}

/// 启动服务（阻塞）。桌面和安卓共用。
pub fn run_server() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let app = app();
    let _ = std::fs::create_dir_all(&app.settings.lock().unwrap().download_dir);
    #[cfg(not(target_os = "android"))]
    std::thread::spawn(clipboard_thread);
    // 任务历史定期落盘：强杀/断电也不丢（最多丢几秒进度）
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(3));
        save_tasks();
        seed_policy_tick();
        auto_clean_done();
        scheduled_tick(); // 定时下载到点启动
        network_retry_tick(); // 断网失败探活自动重试
    });
    // 启动时自动继续未完成（设置开启时）：只续已暂停的，失败的不自动重试
    if current_settings().resume_on_start {
        let ids: Vec<u64> = app.tasks.lock().unwrap().iter().filter_map(|e| {
            let state = match &e.kind {
                TaskKind::Http(t) => *t.state.lock().unwrap(),
                TaskKind::Torrent(t) => *t.state.lock().unwrap(),
            };
            if state == TaskState::Paused { Some(e.id) } else { None }
        }).collect();
        for id in ids {
            resume_task(id);
        }
    }
    let server = match tiny_http::Server::http(("127.0.0.1", PORT)) {
        Ok(s) => Arc::new(s),
        Err(_) => Arc::new(tiny_http::Server::http(("127.0.0.1", 0)).expect("bind")),
    };
    println!("BlankDown 已启动：http://{}", server.server_addr());
    let mut threads = Vec::new();
    for _ in 0..4 {
        let server = server.clone();
        threads.push(std::thread::spawn(move || {
            for req in server.incoming_requests() {
                handle_request(req);
            }
        }));
    }
    for t in threads {
        let _ = t.join();
    }
}

pub fn open_browser() {
    let url = format!("http://127.0.0.1:{PORT}");
    #[cfg(windows)]
    let _ = std::process::Command::new("cmd").args(["/c", "start", "", &url]).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(&url).spawn();
}

// ---------- 安卓入口（JNI） ----------
#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_liubai_downloader_MainActivity_nativeStart(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    data_dir: jni::objects::JString,
    download_dir: jni::objects::JString,
) {
    let data: String = env.get_string(&data_dir).map(|s| s.into()).unwrap_or_default();
    let dl: String = env.get_string(&download_dir).map(|s| s.into()).unwrap_or_default();
    std::env::set_var("LIUBAI_DATA_DIR", &data);
    std::thread::spawn(move || {
        let app = app();
        {
            let mut s = app.settings.lock().unwrap();
            // 只在没保存过可用目录时用默认的，用户在设置里改过的目录重启后保留
            if !dl.is_empty() && !Path::new(&s.download_dir).exists() {
                s.download_dir = dl;
                save_settings(&s);
            }
        }
        run_server();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_pause_not_counted() {
        // 下 60 秒、暂停 300 秒、再下 60 秒 = 120 秒
        let clock = ActiveClock::new(0);
        let t0 = Instant::now();
        clock.start_at(t0);
        clock.stop_at(t0 + Duration::from_secs(60));
        assert_eq!(clock.elapsed_ms_at(t0 + Duration::from_secs(360)), 60_000);
        clock.start_at(t0 + Duration::from_secs(360));
        assert_eq!(clock.elapsed_ms_at(t0 + Duration::from_secs(420)), 120_000);
        clock.stop_at(t0 + Duration::from_secs(420));
        // 重复 stop/start 不重复计
        clock.stop_at(t0 + Duration::from_secs(999));
        assert_eq!(clock.snapshot_ms(), 120_000);
    }

    #[test]
    fn clock_restored_accumulated() {
        let clock = ActiveClock::new(45_000);
        assert_eq!(clock.elapsed_secs(), 45);
    }

    #[test]
    fn category_match_custom_first() {
        let mut s = Settings::default();
        s.categories.insert(0, Category {
            name: "安装包".into(),
            extensions: vec!["apk".into()],
            dir: "APK".into(),
        });
        s.normalize();
        assert_eq!(s.match_category("a.apk").name, "安装包");
        assert_eq!(s.match_category("a.mp4").name, "视频");
        assert_eq!(s.match_category("a.unknown").name, "其他");
        assert_eq!(s.match_category("noext").name, "其他");
        s.download_dir = "/tmp/dl".into();
        assert_eq!(s.category_dir(&s.match_category("a.apk")), PathBuf::from("/tmp/dl/APK"));
        assert_eq!(s.category_dir(&s.match_category("a.mp4")), PathBuf::from("/tmp/dl/视频"));
    }

    #[test]
    fn old_settings_json_compatible() {
        // v0.2.2 的设置文件没有新字段，必须能解析且新字段取默认
        let old = r#"{"threads":8,"classify":true,"clipboard_watch":true,"download_dir":"/tmp","max_concurrent":3,"speed_limit_kbps":0,"proxy_url":"","connect_timeout_secs":15,"retry_count":5,"notify_on_complete":true}"#;
        let mut s: Settings = serde_json::from_str(old).unwrap();
        s.normalize();
        assert_eq!(s.categories.len(), 7);
        assert_eq!(s.file_exists, "rename");
        assert!(s.notify_progress && s.bt_enabled && s.bt_dht && s.bt_seed_enabled);
    }

    #[test]
    fn old_saved_task_compatible() {
        let old = r#"{"id":1,"kind":"http","url":"https://example.com/a.zip","name":"a.zip","state":"done","total":10,"downloaded":10}"#;
        let t: SavedTask = serde_json::from_str(old).unwrap();
        assert_eq!(t.active_ms, 0);
        assert_eq!(t.finished_at, 0);
        // 第二批新字段旧文件没有 = 默认
        assert!(t.save_dir.is_none() && t.hash_sha256.is_none());
        assert_eq!(t.speed_limit_kbps, 0);
        assert_eq!(t.scheduled_at, 0);
        assert_eq!(t.auto_retry_count, 0);
    }

    #[test]
    fn old_settings_new_batch_defaults() {
        let old = r#"{"threads":8,"download_dir":"/tmp"}"#;
        let mut s: Settings = serde_json::from_str(old).unwrap();
        s.normalize();
        assert_eq!(s.retry_interval_secs, 1);
        assert!(!s.follow_last_dir && !s.silent_download && !s.hash_check);
        assert!(!s.wifi_only && !s.low_battery_stop);
        assert!(s.network_auto_retry);
        assert!(s.clipboard_extensions.is_empty() && s.last_save_dir.is_empty());
    }

    #[test]
    fn settings_roundtrip_new_fields() {
        let mut s = Settings::default();
        s.retry_interval_secs = 5;
        s.follow_last_dir = true;
        s.last_save_dir = "/tmp/last".into();
        s.silent_download = true;
        s.clipboard_extensions = vec![".ZIP".into(), " mp4 ".into(), "zip".into()];
        s.hash_check = true;
        s.wifi_only = true;
        s.low_battery_stop = true;
        s.normalize();
        assert_eq!(s.clipboard_extensions, vec!["zip".to_string(), "mp4".to_string()]);
        let text = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back.retry_interval_secs, 5);
        assert!(back.follow_last_dir && back.silent_download && back.hash_check);
        assert!(back.wifi_only && back.low_battery_stop);
        assert_eq!(back.last_save_dir, "/tmp/last");
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        // 跨块边界（100 万个 a，标准向量）
        assert_eq!(sha256_hex(&vec![b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        // 分段喂和一次喂一致（文件流式读的路径）
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut h = Sha256::new();
        for chunk in data.chunks(7777) {
            h.update(chunk);
        }
        let streamed: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(streamed, sha256_hex(&data));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("blankdown-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn file_exists_three_modes() {
        let dir = temp_dir("file-exists");
        std::fs::write(dir.join("a.zip"), b"old").unwrap();
        // skip：返回已有文件
        match resolve_target(&dir, "a.zip", "https://example.com/a.zip", None, "skip") {
            Target::Skip(p) => assert_eq!(p, dir.join("a.zip")),
            Target::Path(_) => panic!("skip 应返回 Skip"),
        }
        // overwrite：原名
        match resolve_target(&dir, "a.zip", "https://example.com/a.zip", None, "overwrite") {
            Target::Path(p) => assert_eq!(p, dir.join("a.zip")),
            Target::Skip(_) => panic!("overwrite 不应 Skip"),
        }
        // rename：避开已有文件
        match resolve_target(&dir, "a.zip", "https://example.com/a.zip", None, "rename") {
            Target::Path(p) => assert_ne!(p, dir.join("a.zip")),
            Target::Skip(_) => panic!("rename 不应 Skip"),
        }
        // 不存在时三档都用原名
        for mode in ["skip", "overwrite", "rename"] {
            match resolve_target(&dir, "b.zip", "https://example.com/b.zip", None, mode) {
                Target::Path(p) => assert_eq!(p, dir.join("b.zip")),
                Target::Skip(_) => panic!("{mode} 对新文件不应 Skip"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn category_custom_dir_absolute_and_relative() {
        let mut s = Settings::default();
        s.download_dir = "/tmp/dl".into();
        s.categories.insert(0, Category { name: "大文件".into(), extensions: vec!["iso".into()], dir: "/mnt/big".into() });
        s.categories.insert(1, Category { name: "游戏".into(), extensions: vec!["pak".into()], dir: "games".into() });
        s.normalize();
        assert_eq!(s.category_dir(&s.match_category("x.iso")), PathBuf::from("/mnt/big"));
        assert_eq!(s.category_dir(&s.match_category("x.pak")), PathBuf::from("/tmp/dl/games"));
        // 无扩展名不命中（种子落盘判断）
        assert!(s.match_category_opt("noext").is_none());
        assert!(s.match_category_opt("x.unknown").is_none());
    }

    #[test]
    fn resolve_save_dir_precedence() {
        let mut s = Settings::default();
        s.download_dir = "/tmp/dl".into();
        s.classify = true;
        // 分类目录
        assert_eq!(s.resolve_save_dir("a.mp4", None), PathBuf::from("/tmp/dl/视频"));
        // 跟随上次位置优先于分类
        s.follow_last_dir = true;
        s.last_save_dir = "/tmp/last".into();
        assert_eq!(s.resolve_save_dir("a.mp4", None), PathBuf::from("/tmp/last"));
        // 任务指定最优先
        assert_eq!(s.resolve_save_dir("a.mp4", Some("/tmp/once")), PathBuf::from("/tmp/once"));
        // 跟随开着但没记过位置：回落分类
        s.last_save_dir = String::new();
        assert_eq!(s.resolve_save_dir("a.mp4", None), PathBuf::from("/tmp/dl/视频"));
        // 关分类：下载目录
        s.follow_last_dir = false;
        s.classify = false;
        assert_eq!(s.resolve_save_dir("a.mp4", None), PathBuf::from("/tmp/dl"));
    }

    #[test]
    fn ua_presets() {
        let mut s = Settings::default();
        s.user_agent = "chrome".into();
        assert!(s.ua_string().contains("Chrome"));
        s.user_agent = "firefox".into();
        assert!(s.ua_string().contains("Firefox"));
        s.user_agent = "edge".into();
        assert!(s.ua_string().contains("Edg/"));
        s.user_agent = "safari".into();
        assert!(s.ua_string().contains("Safari"));
        s.user_agent = "blankdown".into();
        assert!(s.ua_string().starts_with("BlankDown/"));
        s.user_agent = "custom".into();
        s.user_agent_custom = "MyAgent/1.0".into();
        assert_eq!(s.ua_string(), "MyAgent/1.0");
        // custom 留空回落浏览器 UA，不发空 UA
        s.user_agent_custom = "  ".into();
        assert!(s.ua_string().contains("Chrome"));
    }

    #[test]
    fn clipboard_extensions_filter() {
        let mut s = Settings::default();
        // 空列表全放行
        assert!(s.clipboard_link_allowed("https://example.com/a.zip"));
        s.clipboard_extensions = vec!["zip".into(), "mp4".into()];
        s.normalize();
        assert!(s.clipboard_link_allowed("https://example.com/a.zip"));
        assert!(s.clipboard_link_allowed("https://example.com/a.MP4?token=1"));
        assert!(!s.clipboard_link_allowed("https://example.com/a.pdf"));
        assert!(!s.clipboard_link_allowed("https://example.com/download"));
        // 磁力不受扩展名限制
        assert!(s.clipboard_link_allowed("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"));
    }

    #[test]
    fn import_links_parse() {
        let text = "https://example.com/a.zip\n\n# 注释\n2. https://example.com/b.mp4 好看\n磁力：magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=x\n不是链接的一行\n  http://example.com/c.iso  ";
        let links = parse_import_links(text);
        assert_eq!(links, vec![
            "https://example.com/a.zip".to_string(),
            "https://example.com/b.mp4".to_string(),
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=x".to_string(),
            "http://example.com/c.iso".to_string(),
        ]);
        assert!(parse_import_links("").is_empty());
        assert!(parse_import_links("# 只有注释").is_empty());
    }

    #[test]
    fn backup_roundtrip_and_old_backup() {
        let mut s = Settings::default();
        s.threads = 4;
        s.silent_download = true;
        let tasks = vec![SavedTask {
            id: 7, kind: "http".into(), url: "https://example.com/a.zip".into(),
            headers: Vec::new(), name: "a.zip".into(), path: None,
            total: 100, downloaded: 50, state: TaskState::Paused,
            error: None, notice: None, segments: Vec::new(),
            active_ms: 3000, finished_at: 0, save_dir: Some("/tmp/x".into()),
            speed_limit_kbps: 512, scheduled_at: 9999999999,
            hash_sha256: None, auto_retry_count: 2,
        }];
        let backup = make_backup(&s, &tasks);
        let (settings, parsed) = parse_backup(&backup).unwrap();
        assert_eq!(settings.unwrap().threads, 4);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].speed_limit_kbps, 512);
        assert_eq!(parsed[0].scheduled_at, 9999999999);
        // 外面包一层 {backup, mode} 也认
        let wrapped = serde_json::json!({"backup": backup, "mode": "merge"});
        assert!(parse_backup(&wrapped).is_ok());
        // 旧备份（任务没有新字段）能解析
        let old = serde_json::json!({"settings": {"threads": 2}, "tasks": [
            {"id": 1, "kind": "http", "url": "https://example.com/b.zip", "name": "b.zip", "state": "paused"}
        ]});
        let (settings, parsed) = parse_backup(&old).unwrap();
        assert_eq!(settings.unwrap().threads, 2);
        assert_eq!(parsed[0].scheduled_at, 0);
        // 乱填的不是备份
        assert!(parse_backup(&serde_json::json!({"hello": 1})).is_err());
    }

    #[test]
    fn retry_and_auto_retry_delays() {
        assert_eq!(retry_delay_secs(1, 1), 1);
        assert_eq!(retry_delay_secs(2, 3), 6);
        assert_eq!(retry_delay_secs(30, 5), 60); // 封顶
        assert_eq!(retry_delay_secs(0, 5), 0); // 立刻重试
        // 断网退避：至少 15 秒起，翻倍，封顶 15 分钟
        assert_eq!(auto_retry_delay_secs(0, 1), 15);
        assert_eq!(auto_retry_delay_secs(1, 1), 30);
        assert_eq!(auto_retry_delay_secs(2, 1), 60);
        assert_eq!(auto_retry_delay_secs(10, 1), 900);
        assert_eq!(auto_retry_delay_secs(0, 60), 60);
    }

    #[test]
    fn permanent_error_classification() {
        assert!(is_permanent_error("服务器拒绝访问（403），可能需要登录"));
        assert!(is_permanent_error("文件不存在（404），链接可能已失效。"));
        assert!(is_permanent_error("种子/磁力功能已在设置里关闭"));
        assert!(!is_permanent_error("连接超时，网络或服务器太慢"));
        assert!(!is_permanent_error("服务器返回 503，重试 5 次仍失败"));
        assert!(!is_permanent_error("服务器返回 429，重试 5 次仍失败")); // 限流可重试
        assert!(!is_permanent_error("连接中断（reset），正在自动重试…"));
    }

    #[test]
    fn scheduled_state_serde() {
        let t: SavedTask = serde_json::from_str(
            r#"{"id":1,"kind":"http","url":"https://example.com/a.zip","name":"a.zip","state":"scheduled","scheduled_at":9999999999}"#,
        ).unwrap();
        assert_eq!(t.state.as_str(), "scheduled");
        assert_eq!(t.scheduled_at, 9999999999);
    }

    #[test]
    fn restore_preserves_clock_and_schedule() {
        // 下到一半关掉：恢复为暂停，用时累计保留不掺暂停时间
        let mut st: SavedTask = serde_json::from_str(
            r#"{"id":3,"kind":"http","url":"https://example.com/a.zip","name":"a.zip","state":"downloading","active_ms":90000,"speed_limit_kbps":256}"#,
        ).unwrap();
        let entry = entry_from_saved(st.clone(), None);
        match &entry.kind {
            TaskKind::Http(t) => {
                assert_eq!(*t.state.lock().unwrap(), TaskState::Paused);
                assert_eq!(t.clock.elapsed_secs(), 90);
                assert_eq!(t.speed_limit_kbps.load(Ordering::SeqCst), 256);
            }
            _ => panic!("应为直链任务"),
        }
        // 定时任务重启后保持定时
        st.state = TaskState::Scheduled;
        st.scheduled_at = 9999999999;
        let entry = entry_from_saved(st.clone(), None);
        match &entry.kind {
            TaskKind::Http(t) => {
                assert_eq!(*t.state.lock().unwrap(), TaskState::Scheduled);
                assert_eq!(t.scheduled_at.load(Ordering::SeqCst), 9999999999);
            }
            _ => panic!("应为直链任务"),
        }
        // 定时状态但没时间（坏数据）恢复为暂停，不永远等
        st.scheduled_at = 0;
        let entry = entry_from_saved(st, None);
        match &entry.kind {
            TaskKind::Http(t) => assert_eq!(*t.state.lock().unwrap(), TaskState::Paused),
            _ => panic!("应为直链任务"),
        }
    }

    #[test]
    fn rate_limiter_reserve() {
        let limiter = RateLimiter::new();
        // 不限速不等待
        assert_eq!(limiter.reserve(1024 * 1024, 0), Duration::ZERO);
        // 64KB 按 64KB/s：第一块立刻，第二块约等 1 秒（预约制）
        assert!(limiter.reserve(64 * 1024, 64) < Duration::from_millis(100));
        let wait = limiter.reserve(64 * 1024, 64);
        assert!(wait > Duration::from_millis(500) && wait <= Duration::from_secs(2));
    }
}
