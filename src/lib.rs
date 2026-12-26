//! BlankDown 留白下载器核心：直链多线程动态分段下载 + 种子/磁力下载，本地网页界面。
//! 借鉴思路（代码自写）：IDM 动态分段/剪贴板识别、aria2 断点续传、
//! Motrix 简洁界面、FDM 自动分类、qBittorrent 做种信息。
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
        }
    }
}
impl Settings {
    fn normalize(&mut self) {
        self.threads = self.threads.clamp(1, 32);
        self.max_concurrent = self.max_concurrent.clamp(1, 10);
        self.connect_timeout_secs = self.connect_timeout_secs.clamp(3, 120);
        self.retry_count = self.retry_count.min(20);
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

// ---------- 分类（借鉴 FDM） ----------
pub fn classify_dir(filename: &str) -> &'static str {
    let ext = Path::new(filename)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "ts" | "rmvb" => "视频",
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "opus" => "音频",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tiff" => "图片",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "epub"
        | "mobi" | "csv" | "rtf" => "文档",
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "iso" => "压缩包",
        "exe" | "msi" | "apk" | "dmg" | "deb" | "rpm" | "appimage" | "bat" | "sh" => "程序",
        _ => "其他",
    }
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
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Probing,
    Downloading,
    Queued,
    Paused,
    Done,
    Error,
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
}

pub struct TorrentTask {
    url: String,
    name: Mutex<String>,
    handle: Mutex<Option<Arc<librqbit::ManagedTorrent>>>,
    state: Mutex<TaskState>,
    error: Mutex<Option<String>>,
    cached_downloaded: AtomicU64, // 没 handle 时（重启恢复）显示的历史进度
    cached_total: AtomicU64,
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
#[derive(Serialize, Deserialize)]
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
}
fn tasks_path() -> PathBuf { data_dir().join("liubai-tasks.json") }

fn save_tasks() {
    let app = app();
    let saved: Vec<SavedTask> = app.tasks.lock().unwrap().iter().map(|e| match &e.kind {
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
            }
        }
    }).collect();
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
    let mut max_id = 0u64;
    let mut out = Vec::new();
    for st in list {
        max_id = max_id.max(st.id);
        if st.kind == "torrent" {
            // 种子重启后先以历史状态展示，点继续重新入引擎（已下部分靠校验续上）
            let state = match st.state {
                TaskState::Done => TaskState::Done,
                TaskState::Error => TaskState::Error,
                _ => TaskState::Paused,
            };
            out.push(Arc::new(TaskEntry { id: st.id, kind: TaskKind::Torrent(Arc::new(TorrentTask {
                url: st.url, name: Mutex::new(st.name), handle: Mutex::new(None),
                state: Mutex::new(state), error: Mutex::new(st.error),
                cached_downloaded: AtomicU64::new(st.downloaded),
                cached_total: AtomicU64::new(st.total),
            })) }));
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
            out.push(Arc::new(TaskEntry { id: st.id, kind: TaskKind::Http(Arc::new(HttpTask {
                url: st.url, headers: st.headers,
                name: Mutex::new(st.name), path: Mutex::new(path),
                total: AtomicU64::new(st.total),
                downloaded: AtomicU64::new(downloaded),
                state: Mutex::new(state), error: Mutex::new(error),
                notice: Mutex::new(st.notice),
                segments_created: AtomicUsize::new(segs.len()),
                segments: Mutex::new(segs),
                paused: AtomicBool::new(state == TaskState::Paused),
                cancelled: AtomicBool::new(false), failed: AtomicBool::new(false),
                running: AtomicBool::new(false),
                range_mode: AtomicBool::new(range_mode),
                final_name: Mutex::new(None),
                speed_sample: Mutex::new((Instant::now(), downloaded, 0.0)),
                last_progress: Mutex::new(Instant::now()),
            })) }));
        }
    }
    (out, max_id)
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

/// 全局限速：虚拟时间片预约，多 worker 共享一个额度。
fn rate_limit(n: u64) {
    let kbps = current_settings().speed_limit_kbps;
    if kbps == 0 || n == 0 {
        return;
    }
    static SLOT: OnceLock<Mutex<Instant>> = OnceLock::new();
    let slot = SLOT.get_or_init(|| Mutex::new(Instant::now()));
    let wait = {
        let mut next = slot.lock().unwrap();
        let now = Instant::now();
        let start = (*next).max(now);
        let dur = Duration::from_secs_f64(n as f64 / (kbps as f64 * 1024.0));
        // 预约最多领先 2 秒，避免改设置后长时间还债
        *next = (start + dur).min(now + Duration::from_secs(2));
        start.saturating_duration_since(now)
    };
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
    for (attempt, ua) in [UA_BROWSER, UA_ALT].iter().enumerate() {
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

pub fn add_http(url: String, headers: Vec<(String, String)>) -> u64 {
    let app = app();
    let id = app.next_id.fetch_add(1, Ordering::SeqCst);
    let task = Arc::new(HttpTask {
        name: Mutex::new(filename_from(&url, &ureq::http::HeaderMap::new())),
        url,
        headers,
        path: Mutex::new(None),
        total: AtomicU64::new(0),
        downloaded: AtomicU64::new(0),
        state: Mutex::new(TaskState::Downloading),
        error: Mutex::new(None),
        notice: Mutex::new(None),
        segments: Mutex::new(Vec::new()),
        segments_created: AtomicUsize::new(0),
        paused: AtomicBool::new(false),
        cancelled: AtomicBool::new(false),
        failed: AtomicBool::new(false),
        running: AtomicBool::new(false),
        range_mode: AtomicBool::new(false),
        final_name: Mutex::new(None),
        speed_sample: Mutex::new((Instant::now(), 0, 0.0)),
        last_progress: Mutex::new(Instant::now()),
    });
    app.tasks.lock().unwrap().push(Arc::new(TaskEntry { id, kind: TaskKind::Http(task.clone()) }));
    save_tasks();
    spawn_http(task);
    id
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
    // 同时下载任务数上限：超出的排队等，前面的下完自动接上
    let limit = current_settings().max_concurrent;
    if active_http_count() >= limit {
        task.paused.store(false, Ordering::SeqCst);
        *task.state.lock().unwrap() = TaskState::Queued;
        save_tasks();
        return;
    }
    if task.running.swap(true, Ordering::SeqCst) {
        return;
    }
    task.paused.store(false, Ordering::SeqCst);
    task.failed.store(false, Ordering::SeqCst);
    std::thread::spawn(move || {
        run_http(&task);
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
        let base = PathBuf::from(&settings.download_dir);
        let dir = if settings.classify { base.join(classify_dir(&rough_name)) } else { base.clone() };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            *task.error.lock().unwrap() = Some(format!("建不了下载文件夹：{e}"));
            *task.state.lock().unwrap() = TaskState::Error;
            return;
        }
        // 有断点续传记录时走旧路：先探测核对大小再续，避免乐观开下冲掉已有进度
        let candidate = dir.join(&rough_name);
        if sidecar_path(&candidate).exists() && part_path(&candidate).exists() {
            if !resume_from_sidecar(task, &settings, &dir) {
                return;
            }
        } else {
            let path = unique_path_for(&dir, &rough_name, &task.url, None);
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
        let mut final_path = path.clone();
        if let Some(fname) = task.final_name.lock().unwrap().clone() {
            if fname != rough_name_of(&path) {
                let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                let tot = task.total.load(Ordering::SeqCst);
                final_path = unique_path_for(&dir, &fname, &task.url, if tot > 0 { Some(tot) } else { None });
                *task.name.lock().unwrap() = fname;
                *task.path.lock().unwrap() = Some(final_path.clone());
            }
        }
        match std::fs::rename(&part, &final_path) {
            Ok(()) => {
                let _ = std::fs::remove_file(sidecar_path(&path));
                *task.state.lock().unwrap() = TaskState::Done;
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
    // 记录对不上：当新任务乐观开下
    let path = unique_path_for(dir, &p.filename, &task.url, p.total);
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

/// 只要还在真正下进数据，之前的“连接中断重试中”就是过期提示，立刻清掉，
/// 不要一边下得好好的还挂着红字吓人。
fn note_progress(task: &HttpTask) {
    *task.last_progress.lock().unwrap() = Instant::now();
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
        let ua = if attempt % 2 == 0 { UA_BROWSER } else { UA_ALT };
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
                    std::thread::sleep(Duration::from_millis(800 * attempt as u64));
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
                            rate_limit(n as u64);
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
                std::thread::sleep(Duration::from_millis(800 * attempt as u64));
            }
            Err(e) => {
                attempt += 1;
                if attempt > max_retry {
                    *task.error.lock().unwrap() = Some(friendly_http_error(&e));
                    return false;
                }
                std::thread::sleep(Duration::from_millis(800 * attempt as u64));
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

// ---------- 种子/磁力（librqbit，借鉴 qBittorrent 的做种信息展示） ----------
pub fn add_torrent(url: String) -> u64 {
    let app = app();
    let id = app.next_id.fetch_add(1, Ordering::SeqCst);
    let name = magnet_name(&url).unwrap_or_else(|| "种子任务".into());
    let task = Arc::new(TorrentTask {
        url: url.clone(),
        name: Mutex::new(name),
        handle: Mutex::new(None),
        state: Mutex::new(TaskState::Probing),
        error: Mutex::new(None),
        cached_downloaded: AtomicU64::new(0),
        cached_total: AtomicU64::new(0),
    });
    app.tasks.lock().unwrap().push(Arc::new(TaskEntry { id, kind: TaskKind::Torrent(task.clone()) }));
    save_tasks();
    start_torrent(task);
    id
}

fn start_torrent(task: Arc<TorrentTask>) {
    let app = app();
    let url = task.url.clone();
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
                    match librqbit::Session::new(dir).await {
                        Ok(s) => {
                            *app.torrent_session.lock().unwrap() = Some(s.clone());
                            s
                        }
                        Err(e) => {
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
                    *task.error.lock().unwrap() = Some(format!("种子文件下载失败：{e}"));
                    *task.state.lock().unwrap() = TaskState::Error;
                    return;
                }
            }
        };
        let opts = librqbit::AddTorrentOptions { overwrite: true, ..Default::default() };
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
                *task.error.lock().unwrap() = Some(format!("添加种子失败：{e}。磁力链接可能没人做种，元数据拿不到。"));
                *task.state.lock().unwrap() = TaskState::Error;
            }
        }
        save_tasks();
    });
}

fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    let ag = agent();
    let mut resp = ag.get(url).header("User-Agent", UA_BROWSER).call().map_err(|e| friendly_http_error(&e))?;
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
    if t.starts_with("magnet:?") {
        // 磁力没法预先探测有没有人做种，格式对就提示添加
        *app.clipboard_pending.lock().unwrap() = Some(t);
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
                *app.clipboard_pending.lock().unwrap() = Some(t);
            }
            Err(e) => {
                *app.clipboard_notice.lock().unwrap() = Some(format!("剪贴板里的链接下不了：{e}"));
            }
        }
    });
}

// ---------- 任务操作 ----------
fn find_task(id: u64) -> Option<Arc<TaskEntry>> {
    app().tasks.lock().unwrap().iter().find(|t| t.id == id).cloned()
}

fn pause_task(id: u64) {
    if let Some(entry) = find_task(id) {
        match &entry.kind {
            TaskKind::Http(t) => {
                t.paused.store(true, Ordering::SeqCst);
                if !t.running.load(Ordering::SeqCst) {
                    *t.state.lock().unwrap() = TaskState::Paused;
                }
            }
            TaskKind::Torrent(t) => {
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
    save_tasks();
    promote_queued();
}
fn resume_task(id: u64) {
    if let Some(entry) = find_task(id) {
        match &entry.kind {
            TaskKind::Http(t) => spawn_http(t.clone()),
            TaskKind::Torrent(t) => {
                if t.handle.lock().unwrap().is_none() {
                    start_torrent(t.clone()); // 重启恢复的种子重新入引擎
                } else {
                    let app = app();
                    if let (Some(session), Some(handle)) = (app.torrent_session.lock().unwrap().clone(), t.handle.lock().unwrap().clone()) {
                        app.runtime.spawn(async move {
                            let _ = session.unpause(&handle).await;
                        });
                    }
                    *t.state.lock().unwrap() = TaskState::Downloading;
                }
            }
        }
    }
}
fn delete_task(id: u64) {
    let app = app();
    let entry = find_task(id);
    app.tasks.lock().unwrap().retain(|t| t.id != id);
    if let Some(entry) = entry {
        match &entry.kind {
            TaskKind::Http(t) => {
                t.cancelled.store(true, Ordering::SeqCst);
                t.paused.store(true, Ordering::SeqCst);
                if *t.state.lock().unwrap() != TaskState::Done {
                    if let Some(path) = t.path.lock().unwrap().clone() {
                        let _ = std::fs::remove_file(part_path(&path));
                        let _ = std::fs::remove_file(sidecar_path(&path));
                    }
                }
            }
            TaskKind::Torrent(t) => {
                if let (Some(session), Some(handle)) = (app.torrent_session.lock().unwrap().clone(), t.handle.lock().unwrap().clone()) {
                    let tid = handle.id();
                    app.runtime.spawn(async move {
                        let _ = session.delete(tid.into(), false).await;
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
                "notice": if finished { Some("下完了，正在做种（上传分享）。不想做种可以暂停或删除任务。".to_string()) } else { None },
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
            if !valid_download_link(&link) {
                let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": "这不是有效的下载链接（要 http/https 直链或带哈希的磁力链接），没有创建任务。"})));
                return;
            }
            // 真重复（同链接，且正在下或已下完文件还在）才提示已存在；同名不同链接照常下
            let dup = app.tasks.lock().unwrap().iter().find_map(|e| match &e.kind {
                TaskKind::Http(t) if t.url == link => {
                    let st = *t.state.lock().unwrap();
                    let file_ok = t.path.lock().unwrap().as_ref().map(|p| p.exists()).unwrap_or(false);
                    if st == TaskState::Downloading || st == TaskState::Probing || st == TaskState::Queued || (st == TaskState::Done && file_ok) {
                        Some((e.id, st))
                    } else { None }
                }
                _ => None,
            });
            if let Some((dup_id, st)) = dup {
                let msg = if st == TaskState::Done {
                    "这个链接已经下过了，文件就在下载目录里，没有重复创建任务。想重下先删掉旧任务。"
                } else {
                    "这个链接正在下载中，没有重复创建任务。"
                };
                let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": msg, "id": dup_id})));
                return;
            }
            let id = if is_torrent_link(&link) { add_torrent(link) } else { add_http(link, headers) };
            let _ = req.respond(json_response(serde_json::json!({"ok": true, "id": id})));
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
            promote_queued(); // 并发上限调大时排队的立刻接上
            let _ = req.respond(json_response(match err {
                Some(e) => serde_json::json!({"ok": false, "error": e}),
                None => serde_json::json!({"ok": true}),
            }));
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
                    match parts[4] {
                        "pause" => pause_task(id),
                        "resume" => resume_task(id),
                        "delete" => delete_task(id),
                        _ => {}
                    }
                    let _ = req.respond(json_response(serde_json::json!({"ok": true})));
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
    });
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
