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
const MIN_SPLIT: u64 = 192 * 1024; // 智能模式最小段（128–256KB 量级，中等文件也能多段）
const MIN_SPLIT_MAX: u64 = 96 * 1024; // 极速模式最小段（64–128KB 量级）
const UA_BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const UA_ALT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0";

// ---------- 设置 ----------
fn d_threads() -> usize { 8 }
fn d_true() -> bool { true }
fn d_concurrent() -> usize { 3 }
fn d_timeout() -> u64 { 15 }
fn d_retry() -> u32 { 5 }
fn d_rename() -> String { "rename".into() }
fn d_ua() -> String { "smart".into() } // 新装默认智能适配；旧设置显式存了 chrome 等的保持不变
fn d_segment_mode() -> String { "smart".into() }
fn d_fixed_segments() -> usize { 32 }
fn d_low_battery() -> u64 { 20 }
/// 剪贴板默认监视扩展名（新装/未设置时预置；用户选“全部”时空数组+clipboard_extensions_set=true）
pub fn default_clipboard_extensions() -> Vec<String> {
    ["apk","xapk","zip","rar","7z","tar","gz","mp4","mkv","mov","mp3","flac","pdf","iso","torrent","exe","msi","dmg","epub"]
        .iter().map(|e| e.to_string()).collect()
}
/// 内置公开 Tracker（来源：ngosang/trackerslist 的 trackers_best 公开列表，取长期稳定的 udp/http 一批；
/// 安卓版不支持 https tracker，故以 udp/http 为主）。设置里可手动改，POST /api/trackers/update 可拉新列表。
pub fn default_bt_trackers() -> String {
    [
        "udp://tracker.opentrackr.org:1337/announce",
        "udp://open.stealth.si:80/announce",
        "udp://tracker.torrent.eu.org:451/announce",
        "udp://tracker.bittor.pw:1337/announce",
        "udp://public.popcorn-tracker.org:6969/announce",
        "udp://tracker.dler.org:6969/announce",
        "udp://exodus.desync.com:6969/announce",
        "udp://open.demonii.com:1337/announce",
        "udp://tracker.openbittorrent.com:6969/announce",
        "http://tracker.openbittorrent.com:80/announce",
        "udp://opentracker.i2p.rocks:6969/announce",
        "udp://tracker.moeking.me:6969/announce",
        "udp://tracker.0x7c0.com:6969/announce",
        "udp://tracker.skynetcloud.site:6969/announce",
        "udp://tracker.dump.cl:6969/announce",
        "udp://tracker.gmi.gd:6969/announce",
    ].join("\n")
}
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
    #[serde(default = "default_bt_trackers")]
    pub bt_trackers: String, // Tracker，每行一个（新会话生效）；字段缺失=预置公开一批，显式清空=不用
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
    pub clipboard_extensions: Vec<String>, // 剪贴板只监视这些扩展名（磁力不受此限）
    #[serde(default)]
    pub clipboard_extensions_set: bool, // false=从未设置（空数组时填预置）；true+空数组=用户选了“全部都提示”
    #[serde(default)]
    pub hash_check: bool, // 直链下完自动算 SHA-256 并在任务详情下发
    #[serde(default)]
    pub wifi_only: bool, // 仅 Wi-Fi 下载（安卓层执行，核心只存取）
    #[serde(default)]
    pub low_battery_stop: bool, // 低电量暂停（安卓层执行，核心只存取）
    #[serde(default = "d_true")]
    pub network_auto_retry: bool, // 断网失败的任务网络恢复后自动重试（探活+退避，有上限）
    // 注：bt_max_connections 没加——librqbit 8.1 没有连接数上限接口（PeerConnectionOptions 只有超时），不留假设置。
    // ---- v0.2.4 新增（全部带 default，旧设置文件兼容）----
    #[serde(default = "d_segment_mode")]
    pub segment_mode: String, // smart 智能自适应 / max 极速铺满 / fixed 固定段数
    #[serde(default = "d_fixed_segments")]
    pub fixed_segments: usize, // fixed 模式段数 1..=128，默认 32
    #[serde(default = "d_low_battery")]
    pub low_battery_percent: u64, // 低电量暂停阈值 %，5..=95，默认 20（安卓层执行，核心只存取）
    #[serde(default)]
    pub ua_host_memory: std::collections::HashMap<String, String>, // 智能 UA：host -> 上次成功的浏览器标识 key
    // ---- v0.2.7 新增 ----
    #[serde(default)]
    pub ua_speed_test: bool, // 测速选最快：智能 UA 时并行测 5 个标识选最快（默认关）
    #[serde(default)]
    pub ua_host_memory_at: std::collections::HashMap<String, u64>, // host -> 测速选定时刻 unix 秒，7 天过期重测
    #[serde(default)]
    pub host_conn_caps: std::collections::HashMap<String, HostConnCap>, // 429/503 后记住的域名并发上限，24 小时
    // ---- v0.2.9 新增 ----
    #[serde(default = "d_true")]
    pub threads_auto: bool, // 智能选择线程：连接上限自动爬坡到 16 按速度调整；关掉用 threads 手动固定
    // ---- v0.2.12 新增 ----
    #[serde(default)]
    pub auto_open_on_complete: bool, // 普通文件下完自动打开（安卓层执行，默认关）
    #[serde(default)]
    pub auto_install_apk: bool, // APK 下完自动拉起系统安装器（安卓层执行，默认关，不静默安装）
}
#[derive(Clone, Serialize, Deserialize)]
pub struct HostConnCap {
    pub cap: usize,
    pub until: u64, // unix 秒，过期自动失效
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
            bt_trackers: default_bt_trackers(),
            retry_interval_secs: d_retry_interval(),
            follow_last_dir: false,
            last_save_dir: String::new(),
            silent_download: false,
            clipboard_extensions: default_clipboard_extensions(),
            clipboard_extensions_set: false,
            hash_check: false,
            wifi_only: false,
            low_battery_stop: false,
            network_auto_retry: true,
            segment_mode: d_segment_mode(),
            fixed_segments: d_fixed_segments(),
            low_battery_percent: d_low_battery(),
            ua_host_memory: std::collections::HashMap::new(),
            ua_speed_test: false,
            ua_host_memory_at: std::collections::HashMap::new(),
            host_conn_caps: std::collections::HashMap::new(),
            threads_auto: true,
            auto_open_on_complete: false,
            auto_install_apk: false,
        }
    }
}
impl Settings {
    fn normalize(&mut self) {
        self.threads = self.threads.clamp(1, 128);
        // 限速下限 16KiB/s（非零时）：再小 librqbit 令牌桶会拒单块请求、连接直接结束
        self.speed_limit_kbps = clamp_speed_limit_kbps(self.speed_limit_kbps);
        self.bt_upload_limit_kbps = clamp_speed_limit_kbps(self.bt_upload_limit_kbps);
        if !matches!(self.segment_mode.as_str(), "smart" | "max" | "fixed") {
            self.segment_mode = d_segment_mode();
        }
        self.fixed_segments = self.fixed_segments.clamp(1, 128);
        self.low_battery_percent = self.low_battery_percent.clamp(5, 95);
        // UA 站点记忆只留合法 key、host 小写、最多 128 个站点
        self.ua_host_memory.retain(|host, key| {
            !host.trim().is_empty() && host.len() <= 255
                && matches!(key.as_str(), "chrome" | "edge" | "firefox" | "safari" | "blankdown")
        });
        let now = now_unix();
        self.ua_host_memory_at.retain(|h, _| self.ua_host_memory.contains_key(h));
        self.host_conn_caps.retain(|h, c| !h.trim().is_empty() && c.until > now && c.cap >= 1);
        for c in self.host_conn_caps.values_mut() { c.cap = c.cap.clamp(1, 128); }
        if self.host_conn_caps.len() > 128 {
            let keys: Vec<String> = self.host_conn_caps.keys().take(self.host_conn_caps.len() - 128).cloned().collect();
            for k in keys { self.host_conn_caps.remove(&k); }
        }
        if self.ua_host_memory.len() > 128 {
            let keys: Vec<String> = self.ua_host_memory.keys().take(self.ua_host_memory.len() - 128).cloned().collect();
            for k in keys { self.ua_host_memory.remove(&k); }
        }
        self.max_concurrent = self.max_concurrent.clamp(1, 10);
        self.connect_timeout_secs = self.connect_timeout_secs.clamp(3, 120);
        self.retry_count = self.retry_count.min(20);
        if !matches!(self.file_exists.as_str(), "rename" | "overwrite" | "skip") {
            self.file_exists = d_rename();
        }
        if !matches!(self.user_agent.as_str(), "smart" | "chrome" | "firefox" | "edge" | "safari" | "blankdown" | "custom") {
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
        if !self.clipboard_extensions_set {
            if self.clipboard_extensions.is_empty() {
                // 新装/旧设置从未设置过：预置常用扩展名（旧版空=全部的语义就此迁移）
                self.clipboard_extensions = default_clipboard_extensions();
            } else {
                // 旧设置已有自定义列表：视为用户设置过，之后清空才代表“全部”
                self.clipboard_extensions_set = true;
            }
        }
        // 分类表清理：名字去空去重、扩展名统一小写去点、最多 32 类
        let mut seen = std::collections::HashSet::new();
        self.categories.retain(|c| {
            let n = c.name.trim();
            !n.is_empty() && n.chars().count() <= 20 && seen.insert(n.to_string())
        });
        for c in &mut self.categories {
            // 分类名要当文件夹名用：去掉路径分隔符，防 ../ 穿越
            c.name = c.name.trim().replace(['/', '\\'], "_");
            if c.name == "." || c.name == ".." { c.name = "其他".into(); }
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
    /// 剪贴板扩展名过滤：列表为空=用户选了“全部都提示”，全放行；磁力始终放行。
    fn clipboard_link_allowed(&self, url: &str) -> bool {
        if self.clipboard_extensions.is_empty() || url.to_lowercase().starts_with("magnet:") {
            return true;
        }
        let path = url.split(['?', '#']).next().unwrap_or(url);
        let ext = Path::new(path).extension()
            .map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        !ext.is_empty() && self.clipboard_extensions.iter().any(|e| e == &ext)
    }
    /// 分类实际落盘目录：dir 是绝对路径就用它（用户显式指定），留空用分类名，
    /// 相对名拼在下载目录下且剥掉 .. 等穿越成分，绝不跳出下载目录。
    fn category_dir(&self, cat: &Category) -> PathBuf {
        let base = PathBuf::from(&self.download_dir);
        let d = if cat.dir.is_empty() { cat.name.clone() } else { cat.dir.clone() };
        let p = PathBuf::from(&d);
        if p.is_absolute() && !cat.dir.is_empty() {
            p
        } else {
            base.join(safe_relative_path(&d))
        }
    }
    fn ua_string(&self) -> String {
        // smart 无 host 上下文时先给 Chrome（完整候选链走 ua_candidates）
        self.ua_candidates(None).into_iter().next().map(|(_, v)| v).unwrap_or_else(|| UA_BROWSER.into())
    }
    /// 浏览器标识候选链（key, UA 串）：smart 依次 chrome→edge→firefox→safari→blankdown，
    /// 该站点记住的成功项排最前；单选/自定义只给选定的那一个，不偷偷换。
    fn ua_candidates(&self, host: Option<&str>) -> Vec<(&'static str, String)> {
        if self.user_agent == "custom" && !self.user_agent_custom.trim().is_empty() {
            return vec![("custom", self.user_agent_custom.trim().to_string())];
        }
        if self.user_agent != "smart" {
            let key: &'static str = match self.user_agent.as_str() {
                "firefox" => "firefox",
                "edge" => "edge",
                "safari" => "safari",
                "blankdown" => "blankdown",
                _ => "chrome",
            };
            return vec![(key, ua_preset(key))];
        }
        let mut order: Vec<&'static str> = vec!["chrome", "edge", "firefox", "safari", "blankdown"];
        if let Some(h) = host {
            if let Some(saved) = self.ua_host_memory.get(&h.to_lowercase()) {
                if let Some(pos) = order.iter().position(|k| k == saved) {
                    let k = order.remove(pos);
                    order.insert(0, k);
                }
            }
        }
        order.into_iter().map(|k| (k, ua_preset(k))).collect()
    }
}
fn ua_preset(key: &str) -> String {
    match key {
        "firefox" => UA_ALT.into(),
        "edge" => "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0".into(),
        "safari" => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15".into(),
        "blankdown" => format!("BlankDown/{}", env!("CARGO_PKG_VERSION")),
        _ => UA_BROWSER.into(),
    }
}
fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| h.to_lowercase()))
}
/// 智能 UA 成功后记住站点（持久化进设置，变了才写盘）。
fn remember_ua_success(url: &str, key: &str) {
    if key == "custom" {
        return;
    }
    let Some(host) = host_of(url) else { return };
    let app = app();
    let mut s = app.settings.lock().unwrap();
    if s.user_agent != "smart" {
        return;
    }
    if s.ua_host_memory.get(&host).map(|v| v.as_str()) != Some(key) {
        s.ua_host_memory.insert(host.clone(), key.to_string());
        s.ua_host_memory_at.insert(host, now_unix());
        s.normalize();
        save_settings(&s);
    }
}
/// 测速选定后强制记住（含刷新 7 天有效期）。
fn remember_ua_speed_choice(url: &str, key: &str) {
    let Some(host) = host_of(url) else { return };
    let app = app();
    let mut s = app.settings.lock().unwrap();
    s.ua_host_memory.insert(host.clone(), key.to_string());
    s.ua_host_memory_at.insert(host, now_unix());
    s.normalize();
    save_settings(&s);
}
/// 是否需要测速选最快：v0.2.9 起智能适配自带测速，不再单开开关；
/// 智能模式+文件够大（小文件不测，测速流量不划算）+该站选择已过期（7 天）。
fn ua_speed_test_needed(settings: &Settings, host: Option<&str>, total: u64) -> bool {
    if settings.user_agent != "smart" || total < 8 * 1024 * 1024 {
        return false;
    }
    match host {
        None => false,
        Some(h) => {
            let at = settings.ua_host_memory_at.get(&h.to_lowercase()).copied().unwrap_or(0);
            at == 0 || now_unix().saturating_sub(at) > 7 * 24 * 3600
        }
    }
}
/// 429/503 后记住域名并发上限 24 小时（只降不升，取更严的）。
fn note_host_conn_cap(url: &str, cap: usize) {
    let Some(host) = host_of(url) else { return };
    let cap = cap.clamp(1, 128);
    let app = app();
    let mut s = app.settings.lock().unwrap();
    let now = now_unix();
    let existing = s.host_conn_caps.get(&host).filter(|c| c.until > now);
    let cur = existing.map(|c| c.cap);
    let new_cap = cur.map(|c| c.min(cap)).unwrap_or(cap);
    // 上限没变且有效期还长就不写盘：429/503 风暴里多条连接同时触发，
    // 旧版每次都整份设置 fsync 落盘（还占着设置锁），纯属自己打自己。
    if cur == Some(new_cap) && existing.map(|c| c.until > now + 12 * 3600).unwrap_or(false) {
        return;
    }
    s.host_conn_caps.insert(host, HostConnCap { cap: new_cap, until: now + 24 * 3600 });
    s.normalize();
    save_settings(&s);
}
fn host_conn_cap(settings: &Settings, url: &str) -> Option<usize> {
    let host = host_of(url)?;
    settings.host_conn_caps.get(&host).filter(|c| c.until > now_unix()).map(|c| c.cap)
}
/// 相对路径消毒：只保留普通成分，剥掉 ..、.、根和盘符，防分类目录穿越。
fn safe_relative_path(d: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in Path::new(d).components() {
        if let std::path::Component::Normal(c) = comp {
            let c = c.to_string_lossy();
            if c != "." && c != ".." {
                out.push(c.as_ref());
            }
        }
    }
    if out.as_os_str().is_empty() {
        out.push("其他");
    }
    out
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
    // 只在路径/查询里找版本号：主机是 IP 时 127.0.0.1 会被误认成版本 v127.0.0.1
    // （2026-12-28 复测实测 file-v127.0.0.1.bin），先剥掉 scheme://host[:port]
    let after_host = match url.split_once("://") {
        Some((_, rest)) => match rest.find('/') {
            Some(i) => &rest[i..],
            None => "",
        },
        None => url,
    };
    let decoded = percent_decode(after_host);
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
        // 同名跳过要看大小：总大小已知且与已有文件不一致的是另一个文件，改名下，不误跳
        "skip" if p.exists() && total.map(|t| t == 0 || std::fs::metadata(&p).map(|m| m.len() == t).unwrap_or(false)).unwrap_or(true) => Target::Skip(p),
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
/// 同名并发任务的临时文件按任务 ID 唯一化，互不踩踏（旧版 .part 仅作兼容探测）。
fn part_path_for(p: &Path, task_id: u64) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(format!(".part.{task_id}"));
    PathBuf::from(s)
}
fn sidecar_path_for(p: &Path, task_id: u64) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(format!(".liubai.{task_id}.json"));
    PathBuf::from(s)
}
/// 完成改名：rename 策略绝不覆盖已有文件（hard_link 原子占位，撞名自动换唯一名）；
/// overwrite 才先删后改。返回最终落盘路径。
fn finalize_part(part: &Path, desired: &Path, url: &str, total: Option<u64>, file_exists: &str) -> Result<PathBuf, String> {
    if file_exists == "overwrite" {
        if desired != part && desired.exists() {
            let _ = std::fs::remove_file(desired);
        }
        std::fs::rename(part, desired).map_err(|e| e.to_string())?;
        return Ok(desired.to_path_buf());
    }
    let dir = desired.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let name = rough_name_of(desired);
    let mut candidate = desired.to_path_buf();
    for _ in 0..100 {
        match std::fs::hard_link(part, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                candidate = unique_path_for(&dir, &name, url, total);
                if candidate == desired {
                    // unique_path_for 也没避开（极端情况）：加任务无关的随机后缀兜底
                    let stem = Path::new(&name).file_stem().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
                    let ext = Path::new(&name).extension().map(|x| format!(".{}", x.to_string_lossy())).unwrap_or_default();
                    candidate = dir.join(format!("{stem}-{}{ext}", short_url_tag(&format!("{url}{}", now_unix()))));
                }
            }
            Err(_) => {
                // hard_link 不可用（跨文件系统等）：目标不存在才 rename，存在绝不覆盖
                if candidate.exists() {
                    candidate = unique_path_for(&dir, &name, url, total);
                    continue;
                }
                std::fs::rename(part, &candidate).map_err(|e| e.to_string())?;
                return Ok(candidate);
            }
        }
    }
    Err("同名文件太多，改名失败".into())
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
    rate_bps: AtomicU64, // 本段近 10 秒窗口均速（字节/秒），慢连接剔除/救援判断用
    rate_sample: Mutex<(Instant, u64)>,
    last_rescue: Mutex<Option<Instant>>, // 上次被救援拆分时刻，同段 10 秒内不重复拆
    // v0.2.10 慢连接剔除 + 尾部抢占
    rate_history: Mutex<std::collections::VecDeque<(Instant, u64)>>, // (时刻, done) 采样，算近 10 秒均速
    last_bytes_at: Mutex<Instant>, // 最近一次真收到数据的时刻（403 限连接判据用）
    evict_count: AtomicUsize,      // 本段已被慢连接剔除次数，上限 2 防抖动
    avoid_worker: AtomicUsize,     // 剔除后短暂避开的 worker 下标，usize::MAX=无
    avoid_until: Mutex<Option<Instant>>,
    duplicate_tail: AtomicBool,    // 尾部抢占的重复段：与原段尾部重叠，先完成者胜
    duplicate_of: Mutex<Option<std::sync::Weak<Segment>>>, // 重复段指向原段
    tail_settled: AtomicBool,      // 重复段已胜出结算（原段已收缩），之后按普通段对待
    cancelled: AtomicBool,         // 本段已被取消（尾部抢占输了/原段先完成）
    tail_steal_count: AtomicUsize, // 本段被尾部抢占次数，上限 2
}
impl Segment {
    fn new(start: u64, end: u64, done: u64) -> Self {
        Segment {
            start, end: AtomicU64::new(end), done: AtomicU64::new(done),
            active: AtomicBool::new(false), rate_bps: AtomicU64::new(0),
            rate_sample: Mutex::new((Instant::now(), done)),
            last_rescue: Mutex::new(None),
            rate_history: Mutex::new(std::collections::VecDeque::from([(Instant::now(), done)])),
            last_bytes_at: Mutex::new(Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now)),
            evict_count: AtomicUsize::new(0),
            avoid_worker: AtomicUsize::new(usize::MAX),
            avoid_until: Mutex::new(None),
            duplicate_tail: AtomicBool::new(false),
            duplicate_of: Mutex::new(None),
            tail_settled: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            tail_steal_count: AtomicUsize::new(0),
        }
    }
    fn remaining(&self) -> u64 {
        self.end.load(Ordering::SeqCst).saturating_sub(self.start + self.done.load(Ordering::SeqCst))
    }
    fn note_bytes(&self) {
        let done = self.done.load(Ordering::SeqCst);
        let now = Instant::now();
        *self.last_bytes_at.lock().unwrap() = now;
        {
            let mut hist = self.rate_history.lock().unwrap();
            // 采样节流 250ms；保留窗口起点前最后一个样本，窗口均速才算得准
            if hist.back().map(|(t, _)| now.duration_since(*t) >= Duration::from_millis(250)).unwrap_or(true) {
                hist.push_back((now, done));
            } else if let Some(back) = hist.back_mut() {
                back.1 = done;
            }
            while hist.len() > 2 && hist[1].0.elapsed() > Duration::from_secs(10) {
                hist.pop_front();
            }
        }
        let (rate, _span) = self.window_rate();
        if rate > 0 {
            self.rate_bps.store(rate, Ordering::SeqCst);
        }
        let mut sample = self.rate_sample.lock().unwrap();
        *sample = (now, done);
    }
    /// 新连接接手本段时重置测速窗口：剔除判据只看这条连接自己的表现。
    fn reset_rate_window(&self) {
        let done = self.done.load(Ordering::SeqCst);
        *self.rate_history.lock().unwrap() =
            std::collections::VecDeque::from([(Instant::now(), done)]);
        self.rate_bps.store(0, Ordering::SeqCst);
        *self.rate_sample.lock().unwrap() = (Instant::now(), done);
        // 还没真收到数据前不算「在收数据」，403 限连接判据才不会误判
        *self.last_bytes_at.lock().unwrap() =
            Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
    }
    /// 近 10 秒窗口均速与实际观察时长（秒）。观察太短时速率不可靠，调用方按时长把关。
    /// 以当前时刻和当前 done 计算，连接停滞时均速会自然衰减。
    fn window_rate(&self) -> (u64, f64) {
        let now = Instant::now();
        let mut hist = self.rate_history.lock().unwrap();
        while hist.len() > 2 && hist[1].0.elapsed() > Duration::from_secs(10) {
            hist.pop_front();
        }
        let Some(&(t0, d0)) = hist.front() else {
            return (0, 0.0);
        };
        let span = now.duration_since(t0).as_secs_f64();
        if span < 0.5 {
            return (0, span);
        }
        let done = self.done.load(Ordering::SeqCst);
        ((done.saturating_sub(d0) as f64 / span) as u64, span)
    }
}
/// 慢段救援判定：速度低于活跃段中位数 40%、预计拖尾超 10 秒、同段距上次救援超 10 秒。
fn should_rescue(rate: u64, median: u64, remaining: u64, secs_since_rescue: Option<u64>) -> bool {
    rate > 0 && median > 0 && (rate as f64) < median as f64 * 0.4
        && remaining as f64 / rate as f64 > 10.0
        && secs_since_rescue.map(|s| s >= 10).unwrap_or(true)
}
fn median_u64(mut v: Vec<u64>) -> u64 {
    if v.is_empty() { return 0; }
    v.sort_unstable();
    v[v.len() / 2]
}
/// 慢连接剔除判据：近 10 秒窗口均速不到全体活跃连接中位数的 1/4、分段剩余还大
/// （≥512KiB 且按当前速度还要拖 10 秒以上）、观察满 4 秒（防启动抖动误杀）、
/// 同段最多剔 2 次。剔除后分段还回池子，换一条新连接接手。
fn should_evict(rate: u64, median: u64, remaining: u64, observed_secs: f64, evict_count: usize) -> bool {
    median > 0
        && rate > 0
        && (rate as f64) < median as f64 * 0.25
        && remaining >= 512 * 1024
        && remaining as f64 / rate as f64 > 10.0
        && observed_secs >= 4.0
        && evict_count < 2
}
/// 尾部抢占判据：进度进入最后 2%、剩余分段数不超过空闲连接数、
/// 最慢段剩余至少 128KiB（太小抢了也省不下时间）、同段最多抢 2 次且当前无重复段在抢。
fn should_tail_steal(downloaded: u64, total: u64, remaining_segments: usize,
                     idle_connections: usize, slowest_remaining: u64,
                     already_duplicated: bool, steal_count: usize) -> bool {
    total > 0
        && downloaded.saturating_mul(100) >= total.saturating_mul(98)
        && remaining_segments > 0
        && remaining_segments <= idle_connections
        && slowest_remaining >= 128 * 1024
        && !already_duplicated
        && steal_count < 2
}
/// 403 判据：其他连接最近 3 秒还在收数据 = 服务器限连接数（退避重试+记并发上限）；
/// 没人收数据 = 链接过期/真拒绝（重试 3 次判失败）。
fn classify_403(receiving_others: usize) -> bool {
    receiving_others > 0
}
/// 206 严格校验：Content-Range 起止必须与请求完全一致、总长必须给出且与已知总长一致、
/// Content-Length 必须给出且等于范围长度。任何一项不符都不写盘，判失败重试。
/// end=u64::MAX 表示开区间请求（bytes=pos-），此时终点必须是总长-1。
fn validate_range_response(pos: u64, end: u64, known_total: u64,
                           cr: Option<(u64, u64, Option<u64>)>,
                           content_length: Option<u64>) -> Result<u64, String> {
    let Some((cr_start, cr_end, cr_total)) = cr else {
        return Err("服务器返回 206 但没有可解析的 Content-Range".into());
    };
    if cr_start != pos {
        return Err(format!("Content-Range 起点 {cr_start} 与请求起点 {pos} 不一致"));
    }
    let Some(total) = cr_total else {
        return Err("Content-Range 没给总长（*），无法校验文件完整性".into());
    };
    if total == 0 || cr_end >= total {
        return Err(format!("Content-Range 终点 {cr_end} 超出总长 {total}"));
    }
    if known_total > 0 && total != known_total {
        return Err(format!("Content-Range 总长 {total} 与已知总长 {known_total} 不一致，文件可能已变化"));
    }
    let want_end = if end == u64::MAX { total - 1 } else { end - 1 };
    if cr_end != want_end {
        return Err(format!("Content-Range 终点 {cr_end} 与请求终点 {want_end} 不一致"));
    }
    match content_length {
        Some(cl) if cl == cr_end - cr_start + 1 => Ok(total),
        Some(cl) => Err(format!("Content-Length {cl} 与 Content-Range 长度 {} 不一致", cr_end - cr_start + 1)),
        None => Err("206 响应没给 Content-Length，无法校验体长".into()),
    }
}
/// HTTP 校验器（RFC 9110）：强 ETag 优先，没有强 ETag 用 Last-Modified 日期退路；
/// 弱 ETag（W/ 开头）规范明说不能用于 If-Range，绝不采用。
#[derive(Clone, PartialEq, Debug)]
pub struct Validator {
    pub value: String, // If-Range 原文（强 ETag 含引号 / HTTP 日期原文）
    pub is_etag: bool,
}
fn validator_from_headers(etag: Option<&str>, last_modified: Option<&str>) -> Option<Validator> {
    if let Some(e) = etag.map(|v| v.trim()).filter(|v| !v.is_empty()) {
        if !e.starts_with("W/") {
            return Some(Validator { value: e.to_string(), is_etag: true });
        }
        // 弱 ETag 不用，落到日期退路
    }
    last_modified.map(|v| v.trim()).filter(|v| !v.is_empty())
        .map(|v| Validator { value: v.to_string(), is_etag: false })
}
fn validator_from_response(headers: &ureq::http::HeaderMap) -> Option<Validator> {
    validator_from_headers(
        headers.get("etag").and_then(|v| v.to_str().ok()),
        headers.get("last-modified").and_then(|v| v.to_str().ok()),
    )
}
#[derive(PartialEq, Debug)]
enum ValidatorDecision {
    Keep,    // 无新信息或与保存一致
    Capture, // 还没下到字节，保存这个校验器（与即将写入的字节同源）
    Changed, // 与保存的不一致：服务器文件已换版，绝不写盘
}
/// 校验器判定：同类不一致 = 换版；异类（保存日期、响应强 ETag 等）只在还没字节时
/// 升级保存，已有字节时不默默覆盖（新校验器可能对应新版字节，覆盖等于没校验）。
fn decide_validator(saved: Option<&Validator>, observed: Option<&Validator>,
                    downloaded: u64) -> ValidatorDecision {
    let Some(obs) = observed else { return ValidatorDecision::Keep };
    match saved {
        None => if downloaded == 0 { ValidatorDecision::Capture } else { ValidatorDecision::Keep },
        Some(sv) if sv.is_etag == obs.is_etag => {
            if sv.value == obs.value { ValidatorDecision::Keep } else { ValidatorDecision::Changed }
        }
        Some(_) => if downloaded == 0 { ValidatorDecision::Capture } else { ValidatorDecision::Keep },
    }
}

/// 限速下限钳制：非零限速至少 16KiB/s。librqbit 令牌桶容量小于单块请求（16KiB）时
/// 请求会被拒、连接直接结束（功课第 2 节的坑）；直链同理避免极小限速假死。
fn clamp_speed_limit_kbps(kbps: u64) -> u64 {
    if kbps == 0 { 0 } else { kbps.max(16) }
}

pub struct HttpTask {
    id: u64,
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
    expected_sha256: Mutex<Option<String>>, // 用户给的预期哈希，下完对照下发 hash_ok
    active_connections: AtomicUsize, // 当前真正连着在下的连接数（详情页真实值）
    allowed_workers: AtomicUsize,    // 智能模式当前放行的 worker 数（分批增减）
    segment_mode: Mutex<String>,     // 本次运行采用的分段模式快照
    threads_limit: AtomicUsize,      // 本次运行的连接上限快照
    category: Mutex<String>,         // 建任务时定的分类，设置改了不串类
    part_override: Mutex<Option<PathBuf>>,    // 恢复旧版 .part 时沿用旧临时文件
    sidecar_override: Mutex<Option<PathBuf>>,
    conn_cap: AtomicUsize, // 429/503/403限连接后本任务并发上限，0=不限（域名上限另存设置 24 小时）
    force_new_copy: bool, // v0.2.11 再下一份：强制改名避开旧文件、不续旧 .part、不删旧任务旧文件
    resume_pending: AtomicBool, // 暂停收尾中又点继续：收尾后自动重跑，不丢这次继续
    // v0.2.10 Range 降级 + 慢连接剔除/尾部抢占计数
    range_downgrade_pending: AtomicBool, // 分段请求被回 200：停掉所有 worker 后降级单连接
    sequential_mode: AtomicBool,         // 已降级：只发普通 GET 顺序下，不再发 Range
    slow_evictions: AtomicUsize,         // 慢连接剔除次数（详情下发，测试证据）
    tail_steals: AtomicUsize,            // 尾部抢占次数（详情下发，测试证据）
    accounting: Mutex<()>,               // 段 done/任务 downloaded 记账锁，防重叠段重复计数
    // v0.2.13 下午功课：续传校验器（强 ETag/Last-Modified），防同大小换版拼坏文件
    validator: Mutex<Option<Validator>>, // 与已存字节同源的校验器，持久化随任务记录
    validator_restarts: AtomicU32,       // 因换版自动整份重下已用次数（只自动一次，手动继续清零）
    file_changed_pending: AtomicBool,    // 检出换版：停全部 worker 后整份重下（或第二次报错）
    pending_validator: Mutex<Option<Validator>>, // 换版响应带来的新校验器，重下时才采用
    pending_total: AtomicU64,            // 换版响应给出的新总长，0=未知
    no_validator_logged: AtomicBool,     // 「本次续传无校验器」只记一次日志
}
impl HttpTask {
    fn part_file(&self, path: &Path) -> PathBuf {
        self.part_override.lock().unwrap().clone().unwrap_or_else(|| part_path_for(path, self.id))
    }
    fn sidecar_file(&self, path: &Path) -> PathBuf {
        self.sidecar_override.lock().unwrap().clone().unwrap_or_else(|| sidecar_path_for(path, self.id))
    }
    fn clear_error(&self) {
        // 已判失败时不许清红字：其他段迟到完成/进度不能把失败原因抹掉
        if !self.failed.load(Ordering::SeqCst) {
            *self.error.lock().unwrap() = None;
        }
    }
}

pub struct TorrentTask {
    id: u64,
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
    speed_limit_kbps: AtomicU64, // 单任务限速：入引擎时经 ratelimits 生效，运行时改走暂停→移出→重新入引擎
    scheduled_at: AtomicU64,
    auto_retry_count: AtomicU32,
    next_retry_at: AtomicU64,
    path: Mutex<Option<String>>, // 落盘路径（输出目录/种子名），重启恢复也下发
    category: Mutex<String>,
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
    torrent_session_init: tokio::sync::Mutex<()>, // 建会话串行化，防并发建两个会话
    bt_listen_port: AtomicU64, // 种子监听端口实际值，0=会话未建（详情/设置下发）
    runtime: tokio::runtime::Runtime,
}

static APP: OnceLock<Arc<App>> = OnceLock::new();

pub fn app() -> Arc<App> {
    APP.get_or_init(|| {
        let settings = load_settings();
        sync_global_speed_limit(settings.speed_limit_kbps);
        let (restored, max_id) = load_tasks();
        // 任务 ID 永不复用：计数单独持久化，删光任务重启也不从头编号
        let stored_next = std::fs::read_to_string(data_dir().join("liubai-next-id.txt"))
            .ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0);
        Arc::new(App {
            settings: Mutex::new(settings),
            tasks: Mutex::new(restored),
            next_id: AtomicU64::new(stored_next.max(max_id + 1).max(1)),
            clipboard_pending: Mutex::new(None),
            clipboard_seen: Mutex::new(String::new()),
            clipboard_dismissed: Mutex::new(load_dismissed()),
            clipboard_notice: Mutex::new(None),
            clipboard_gen: AtomicU64::new(0),
            torrent_session: Mutex::new(None),
            torrent_session_init: tokio::sync::Mutex::new(()),
            bt_listen_port: AtomicU64::new(0),
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        })
    })
    .clone()
}

/// 原子写文件：唯一临时文件写完再 rename，旧文件先留 .bak，崩溃/断电不丢整表。
fn atomic_write(path: &Path, text: &str) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let uniq = format!(".tmp.{}-{n}", std::process::id());
    let mut tmp_os = path.as_os_str().to_owned();
    tmp_os.push(&uniq);
    let tmp = PathBuf::from(tmp_os);
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        let _ = f.sync_all();
    }
    if path.exists() {
        // 旧文件直接改名成 .bak（不再整份复制一遍）：周期落盘每几秒一次，
        // 复制等于双倍写闪存。改名与换新之间崩溃时主文件暂缺，
        // read_with_bak/parse_with_bak 会回落 .bak，恢复语义不变。
        let mut bak_os = path.as_os_str().to_owned();
        bak_os.push(".bak");
        let _ = std::fs::rename(path, PathBuf::from(bak_os));
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}
/// 读文件，主文件损坏/缺失时回落 .bak。
fn read_with_bak(path: &Path) -> Option<String> {
    if let Ok(t) = std::fs::read_to_string(path) {
        if !t.trim().is_empty() {
            return Some(t);
        }
    }
    let mut bak_os = path.as_os_str().to_owned();
    bak_os.push(".bak");
    std::fs::read_to_string(PathBuf::from(bak_os)).ok()
}
fn parse_with_bak<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    if let Ok(t) = std::fs::read_to_string(path) {
        if let Ok(v) = serde_json::from_str(&t) {
            return Some(v);
        }
    }
    let mut bak_os = path.as_os_str().to_owned();
    bak_os.push(".bak");
    std::fs::read_to_string(PathBuf::from(bak_os)).ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}
/// 分配新任务 ID 并立刻持久化计数，ID 永不复用。
fn alloc_task_id() -> u64 {
    let app = app();
    let id = app.next_id.fetch_add(1, Ordering::SeqCst);
    let _ = atomic_write(&data_dir().join("liubai-next-id.txt"), &(id + 1).to_string());
    id
}
fn dismissed_path() -> PathBuf { data_dir().join("liubai-clipboard-dismissed.json") }
fn load_dismissed() -> std::collections::HashSet<String> {
    parse_with_bak::<Vec<String>>(&dismissed_path())
        .map(|v| v.into_iter().collect()).unwrap_or_default()
}
fn remember_dismissed(link: &str) {
    let app = app();
    let mut set = app.clipboard_dismissed.lock().unwrap();
    if set.insert(link.to_string()) {
        // 只留最近一批，防无限膨胀（HashSet 无序，超限随机清一半可接受）
        if set.len() > 500 {
            let keep: Vec<String> = set.iter().take(250).cloned().collect();
            *set = keep.into_iter().collect();
            set.insert(link.to_string());
        }
        if let Ok(t) = serde_json::to_string(&set.iter().collect::<Vec<_>>()) {
            let _ = atomic_write(&dismissed_path(), &t);
        }
    }
}
// ---------- 本机接口鉴权 token ----------
// 核心启动生成随机 token 写 data_dir/core-token.txt（0600），安卓侧读同一文件，
// 请求带 header X-BlankDown-Token 或 ?token=。桌面 ui 同源打开时走 ?token= 兼容。
fn core_token() -> String {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| {
        let token = random_hex_32();
        let dir = data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("core-token.txt");
        // 直接写不走 atomic_write，避免 .bak 里留旧 token
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path) {
                let _ = f.write_all(token.as_bytes());
            }
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        #[cfg(not(unix))]
        {
            let _ = std::fs::write(&path, &token);
        }
        token
    }).clone()
}
fn random_hex_32() -> String {
    let mut buf = [0u8; 32];
    #[cfg(unix)]
    {
        use std::io::Read as _;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            if f.read_exact(&mut buf).is_ok() {
                return buf.iter().map(|b| format!("{b:02x}")).collect();
            }
        }
    }
    // 兜底：时间+进程+地址混合哈希（非 unix 或 urandom 不可用时）
    let mut seed = format!("{}-{}-{:p}", now_unix(), std::process::id(), &buf);
    let mut out = String::new();
    for _ in 0..4 {
        let mut h = Sha256::new();
        h.update(seed.as_bytes());
        let digest = h.finalize();
        out.push_str(&digest[..8].iter().map(|b| format!("{b:02x}")).collect::<String>());
        seed = out.clone();
    }
    out
}
fn token_matches(given: &str) -> bool {
    let expected = core_token();
    if given.len() != expected.len() {
        return false;
    }
    // 常量时间比较
    given.bytes().zip(expected.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}
fn settings_path() -> PathBuf {
    data_dir().join("liubai-settings.json")
}
fn load_settings() -> Settings {
    let mut s: Settings = parse_with_bak(&settings_path()).unwrap_or_default();
    s.normalize();
    if s.download_dir.is_empty() {
        s.download_dir = default_download_dir().to_string_lossy().into_owned();
    }
    s
}
fn current_settings() -> Settings { app().settings.lock().unwrap().clone() }
fn save_settings(s: &Settings) {
    // 全局限速原子共享值跟随设置：任何路径保存设置都立刻对直链生效
    sync_global_speed_limit(s.speed_limit_kbps);
    if let Ok(t) = serde_json::to_string_pretty(s) {
        let _ = atomic_write(&settings_path(), &t);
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
    // ---- v0.2.4 ----
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(default)]
    category: String,
    #[serde(default)]
    part_path: Option<String>, // 直链临时文件实际路径（同名并发唯一化后靠它恢复）
    // ---- v0.2.13 下午功课：续传校验器（旧任务文件没有 = 无校验器维持现状）----
    #[serde(default)]
    validator_value: Option<String>,
    #[serde(default)]
    validator_is_etag: bool,
    #[serde(default)]
    validator_restarts: u32,
}
fn tasks_path() -> PathBuf { data_dir().join("liubai-tasks.json") }

fn snapshot_saved_tasks() -> Vec<SavedTask> {
    let app = app();
    // 先克隆任务表（Arc）再组装：组装要逐个锁任务字段、查种子 stats，
    // 全程占着任务表锁会堵住加任务/暂停/列表轮询。
    let tasks: Vec<Arc<TaskEntry>> = app.tasks.lock().unwrap().clone();
    tasks.iter().map(|e| match &e.kind {
        TaskKind::Http(t) => {
            // 先把 path 克隆出来再组装：同一表达式里对 t.path 锁两次会自死锁
            // （临时 MutexGuard 活到整个结构体表达式结束，part_path 再锁就永远等自己）。
            // v0.2.4 加 part_path 时踩中：加任务卡死在 save_tasks，界面报核心没响应。
            let path = t.path.lock().unwrap().clone();
            let part_path = path.as_ref().map(|p| t.part_file(p).to_string_lossy().into_owned());
            let validator = t.validator.lock().unwrap().clone();
            SavedTask {
            id: e.id, kind: "http".into(), url: t.url.clone(), headers: t.headers.clone(),
            name: t.name.lock().unwrap().clone(),
            path: path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            total: t.total.load(Ordering::SeqCst),
            downloaded: t.downloaded.load(Ordering::SeqCst),
            state: *t.state.lock().unwrap(),
            error: t.error.lock().unwrap().clone(),
            notice: t.notice.lock().unwrap().clone(),
            segments: t.segments.lock().unwrap().iter()
                .filter(|sg| !sg.duplicate_tail.load(Ordering::SeqCst) || sg.tail_settled.load(Ordering::SeqCst))
                .map(|sg| (sg.start, sg.end.load(Ordering::SeqCst), sg.done.load(Ordering::SeqCst))).collect(),
            active_ms: t.clock.snapshot_ms(),
            finished_at: t.finished_at.load(Ordering::SeqCst),
            save_dir: t.save_dir.lock().unwrap().clone(),
            speed_limit_kbps: t.speed_limit_kbps.load(Ordering::SeqCst),
            scheduled_at: t.scheduled_at.load(Ordering::SeqCst),
            hash_sha256: t.hash_sha256.lock().unwrap().clone(),
            auto_retry_count: t.auto_retry_count.load(Ordering::SeqCst),
            expected_sha256: t.expected_sha256.lock().unwrap().clone(),
            category: t.category.lock().unwrap().clone(),
            part_path,
            validator_value: validator.as_ref().map(|v| v.value.clone()),
            validator_is_etag: validator.as_ref().map(|v| v.is_etag).unwrap_or(false),
            validator_restarts: t.validator_restarts.load(Ordering::SeqCst),
            }
        }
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
                name: t.name.lock().unwrap().clone(),
                path: t.path.lock().unwrap().clone(),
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
                expected_sha256: None,
                category: t.category.lock().unwrap().clone(),
                part_path: None,
                validator_value: None,
                validator_is_etag: false,
                validator_restarts: 0,
            }
        }
    }).collect()
}

fn save_tasks() {
    // 串行化 + 内容没变不写：后台 tick 每 3 秒调一次，空闲/暂停/已完成时
    // 旧版也照样写临时文件+fsync+改名，手机闪存白白磨损还抢下载 IO。
    // 串行化顺带避免多个调用方同时 atomic_write 同一文件互相覆盖 .bak。
    static SAVE_LOCK: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    let mut last = SAVE_LOCK.get_or_init(|| Mutex::new(None)).lock().unwrap();
    let saved = snapshot_saved_tasks();
    if let Ok(text) = serde_json::to_string(&saved) {
        if last.as_deref() == Some(text.as_str()) && tasks_path().exists() {
            return;
        }
        if atomic_write(&tasks_path(), &text).is_ok() {
            *last = Some(text);
        }
    }
}

fn load_tasks() -> (Vec<Arc<TaskEntry>>, u64) {
    let list: Vec<SavedTask> = parse_with_bak(&tasks_path()).unwrap_or_default();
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
        // 已完成任务的旧红字启动恢复时清掉
        let error = if state == TaskState::Done { None } else { st.error };
        Arc::new(TaskEntry { id, kind: TaskKind::Torrent(Arc::new(TorrentTask {
            id,
            url: st.url, name: Mutex::new(st.name), handle: Mutex::new(None),
            state: Mutex::new(state), error: Mutex::new(error),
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
            path: Mutex::new(st.path.clone()),
            category: Mutex::new(st.category.clone()),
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
                } else {
                    error = None; // 已完成旧红字清掉
                }
            }
            TaskState::Error => {}
            TaskState::Scheduled if st.scheduled_at > 0 => {}
            _ => state = TaskState::Paused, // 下到一半关的，恢复为已暂停可续传
        }
        let segs: Vec<Arc<Segment>> = st.segments.iter()
            .map(|&(start, end, done)| Arc::new(Segment::new(start, end, done))).collect();
        let downloaded = if segs.is_empty() { st.downloaded }
            else { segs.iter().map(|x| x.done.load(Ordering::SeqCst)).sum() };
        let range_mode = segs.len() > 1 || (st.total > 0 && segs.len() == 1 && segs[0].end.load(Ordering::SeqCst) != u64::MAX);
        Arc::new(TaskEntry { id, kind: TaskKind::Http(Arc::new(HttpTask {
            id,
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
            expected_sha256: Mutex::new(st.expected_sha256.clone()),
            active_connections: AtomicUsize::new(0),
            allowed_workers: AtomicUsize::new(1),
            segment_mode: Mutex::new(d_segment_mode()),
            threads_limit: AtomicUsize::new(d_threads()),
            category: Mutex::new(st.category.clone()),
            part_override: Mutex::new(st.part_path.as_ref().map(PathBuf::from)),
            sidecar_override: Mutex::new(None),
        conn_cap: AtomicUsize::new(0),
        force_new_copy: false,
        resume_pending: AtomicBool::new(false),
            range_downgrade_pending: AtomicBool::new(false),
            sequential_mode: AtomicBool::new(false),
            slow_evictions: AtomicUsize::new(0),
            tail_steals: AtomicUsize::new(0),
            accounting: Mutex::new(()),
            validator: Mutex::new(st.validator_value.clone().map(|value| Validator {
                value, is_etag: st.validator_is_etag })),
            validator_restarts: AtomicU32::new(st.validator_restarts),
            file_changed_pending: AtomicBool::new(false),
            pending_validator: Mutex::new(None),
            pending_total: AtomicU64::new(0),
            no_validator_logged: AtomicBool::new(false),
        })) })
    }
}

// ---------- 直链探测（智能接管判断也用它） ----------
#[derive(Clone)]
pub struct Probe {
    pub total: Option<u64>,
    pub range_ok: bool,
    pub filename: String,
    pub content_type: String,
    pub status: u16,
    pub final_url: String,
    pub validator: Option<Validator>, // 探测响应带的强 ETag/Last-Modified（弱 ETag 已滤掉）
}

/// 有效代理：手动设置优先；留空读系统代理环境变量（HTTPS_PROXY 等，大小写都认）。
fn effective_proxy(manual: &str) -> (String, &'static str) {
    let manual = manual.trim();
    if !manual.is_empty() {
        return (manual.to_string(), "manual");
    }
    for key in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim().to_string();
            if !v.is_empty() {
                let v = if v.contains("://") { v } else { format!("http://{v}") };
                return (v, "system_env");
            }
        }
    }
    (String::new(), "none")
}
/// 代理豁免判据（纯函数，no_proxy 为 NO_PROXY/no_proxy 的值）：
/// localhost/127.0.0.0/8/::1 永远直连；NO_PROXY 支持 *、域名后缀（example.com 或
/// .example.com 都认）、host:port（端口对上才豁免）、IPv4 CIDR（如 192.168.0.0/16）。
fn proxy_bypassed_for(host: &str, port: Option<u16>, no_proxy: &str) -> bool {
    let host = host.trim().trim_matches(['[', ']']).to_lowercase();
    if host.is_empty() {
        return false;
    }
    if host == "localhost" || host.ends_with(".localhost") || host == "::1" {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        if ip.is_loopback() {
            return true;
        }
    }
    for entry in no_proxy.split([',', ' ', ';', '\t']) {
        let entry = entry.trim().to_lowercase();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        // CIDR（IPv4）
        if let Some((net, bits)) = entry.split_once('/') {
            if let (Ok(net_ip), Ok(bits), Ok(host_ip)) = (
                net.parse::<std::net::Ipv4Addr>(),
                bits.parse::<u32>(),
                host.parse::<std::net::Ipv4Addr>(),
            ) {
                if bits <= 32 {
                    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
                    if (u32::from(net_ip) & mask) == (u32::from(host_ip) & mask) {
                        return true;
                    }
                }
            }
            continue;
        }
        // host:port（IPv6 条目带冒号多，不按端口拆，只做精确匹配）
        let (entry_host, entry_port) = match entry.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') && p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
                (h.to_string(), p.parse::<u16>().ok())
            }
            _ => (entry.clone(), None),
        };
        if let Some(ep) = entry_port {
            if port != Some(ep) {
                continue;
            }
        }
        let entry_host = entry_host.trim_start_matches('.').trim_matches(['[', ']']);
        if host == entry_host || host.ends_with(&format!(".{entry_host}")) {
            return true;
        }
    }
    false
}
/// 这个 URL 是否绕过代理直连：读 NO_PROXY/no_proxy 环境变量，localhost 永远直连。
/// 手动设置的代理同样豁免（本地服务走代理必失败，附带发现的根因）。
fn proxy_bypassed(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false };
    let Some(host) = parsed.host_str() else { return false };
    let no_proxy = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    proxy_bypassed_for(host, parsed.port_or_known_default(), &no_proxy)
}
/// 按 URL 算有效代理：豁免的返回空（直连），其余走 effective_proxy。
fn effective_proxy_for_url(manual: &str, url: &str) -> (String, &'static str) {
    if proxy_bypassed(url) {
        return (String::new(), "bypass");
    }
    effective_proxy(manual)
}
/// 连接 IP 族：Any 先行，被重置/拒绝时依次换 IPv4、IPv6 重试（见 call_with_family_fallback）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnFamily { Any, V4, V6 }
impl ConnFamily {
    fn ip_family(self) -> ureq::config::IpFamily {
        match self {
            ConnFamily::Any => ureq::config::IpFamily::Any,
            ConnFamily::V4 => ureq::config::IpFamily::Ipv4Only,
            ConnFamily::V6 => ureq::config::IpFamily::Ipv6Only,
        }
    }
    fn cache_key(self) -> u8 { match self { ConnFamily::Any => 0, ConnFamily::V4 => 4, ConnFamily::V6 => 6 } }
}
fn agent_for_url(url: &str) -> ureq::Agent { agent_for_url_family(url, ConnFamily::Any) }
fn agent_for_url_family(url: &str, family: ConnFamily) -> ureq::Agent {
    // 只读需要的字段，不整份克隆 Settings（每段建连接都走这里）
    let timeout = app().settings.lock().unwrap().connect_timeout_secs;
    agent_for_url_family_timeouts(url, family, timeout, timeout.saturating_mul(2).max(30))
}
fn agent_for_url_family_timeouts(url: &str, family: ConnFamily, connect_secs: u64, recv_secs: u64) -> ureq::Agent {
    // 按（有效代理， 超时）缓存 Agent：连接池复用，设置改了自动换新 Agent 生效
    let proxy_manual = app().settings.lock().unwrap().proxy_url.clone();
    let (proxy_url, _source) = effective_proxy_for_url(&proxy_manual, url);
    // 缓存几条（直连/走代理各一份），豁免与非豁免交替时不反复重建丢连接池
    static AGENT: OnceLock<Mutex<Vec<(String, u64, u64, u8, ureq::Agent)>>> = OnceLock::new();
    let cache = AGENT.get_or_init(|| Mutex::new(Vec::new()));
    let mut guard = cache.lock().unwrap();
    if let Some((_, _, _, _, ag)) = guard.iter().find(|(p, c, r, f, _)| *p == proxy_url && *c == connect_secs && *r == recv_secs && *f == family.cache_key()) {
        return ag.clone();
    }
    // 缓存未命中才建 TLS 配置：命中时白建一份（系统证书库配置）纯浪费
    // 用系统证书库（企业/校园网代理的证书也能认），安卓上用内置 Mozilla 根证书
    #[cfg(not(target_os = "android"))]
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    #[cfg(target_os = "android")]
    let tls = ureq::tls::TlsConfig::builder().build();
    let mut builder = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(connect_secs)))
        .timeout_recv_response(Some(Duration::from_secs(recv_secs)))
        .max_redirects(10)
        .http_status_as_error(false)
        // ureq 默认每主机只留 3 条空闲连接、总共 10 条、15 秒过期：16 段下载
        // 段完成/暂停恢复/重试成波时多出的连接被关掉，下次重走 TCP+TLS 握手。
        // 放宽到每主机 32、总 64、60 秒，空闲连接只占少量缓冲内存。
        .max_idle_connections(64)
        .max_idle_connections_per_host(32)
        .max_idle_age(Duration::from_secs(60))
        .ip_family(family.ip_family())
        .tls_config(tls);
    // 必须显式设置（含 None）：ureq 默认自己读环境变量代理，
    // 不显式关掉的话 localhost/NO_PROXY 豁免会被它绕回去。
    builder = builder.proxy(
        if proxy_url.is_empty() { None } else { ureq::Proxy::new(&proxy_url).ok() });
    let ag: ureq::Agent = builder.build().into();
    guard.push((proxy_url, connect_secs, recv_secs, family.cache_key(), ag.clone()));
    if guard.len() > 12 {
        guard.remove(0);
    }
    ag
}

/// 连接层错误（重置/拒绝/不可达/断管）：换 IP 族重试可能成功。
/// 根源：开着 VPN（TUN）时 DNS 常先给 IPv6 或 fake-ip 地址，隧道不支持该族时
/// 连接被直接 RST；ureq 内部只对 refused/unreachable 换下一个地址，
/// ConnectionReset 直接放弃、永不试 IPv4，浏览器靠 Happy Eyeballs 掩盖了这点。
fn is_conn_layer_error(e: &ureq::Error) -> bool {
    match e {
        ureq::Error::Io(io) => matches!(io.kind(),
            std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::NetworkUnreachable
            | std::io::ErrorKind::NetworkDown
            | std::io::ErrorKind::AddrNotAvailable
            | std::io::ErrorKind::UnexpectedEof),
        _ => false,
    }
}
/// 每个域名上次连通的 IP 族：开着 VPN 时 Any 常先撞重置再回退 IPv4，
/// 不记住的话探测 HEAD、Range、每段下载都要重复撞一次。记住后下次直接
/// 用能通的那族，撞错了仍按顺序回退其余族并更新记忆（VPN 开关后自愈）。
fn family_memory() -> &'static Mutex<std::collections::HashMap<String, ConnFamily>> {
    static MEM: OnceLock<Mutex<std::collections::HashMap<String, ConnFamily>>> = OnceLock::new();
    MEM.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}
fn family_order(remembered: Option<ConnFamily>) -> Vec<ConnFamily> {
    let mut order = Vec::with_capacity(3);
    if let Some(f) = remembered {
        order.push(f);
    }
    for f in [ConnFamily::Any, ConnFamily::V4, ConnFamily::V6] {
        if !order.contains(&f) {
            order.push(f);
        }
    }
    order
}
/// 发请求并在连接层错误时换 IP 族重试：记住的族优先，其余 Any → IPv4 → IPv6。
/// 每次换族都用独立 Agent（独立连接池），顺带避开 VPN 开关后池里死连接。
/// 非连接层错误（状态码、协议、证书等）不重试，原样返回。
fn call_with_family_fallback<T>(url: &str, make: impl FnMut(ureq::Agent) -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
    call_with_family_fallback_timed(url, None, make)
}
/// 同上，但可给探测封顶超时（连接/等响应头），不让慢服务器把探测拖到几十秒。
fn call_with_family_fallback_timed<T>(url: &str, timeouts: Option<(u64, u64)>, mut make: impl FnMut(ureq::Agent) -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
    let host = host_of(url);
    let remembered = host.as_ref().and_then(|h| family_memory().lock().unwrap().get(h).copied());
    let mut last_err: Option<ureq::Error> = None;
    for family in family_order(remembered) {
        let ag = match timeouts {
            Some((connect, recv)) => agent_for_url_family_timeouts(url, family, connect, recv),
            None => agent_for_url_family(url, family),
        };
        match make(ag) {
            Ok(v) => {
                if let Some(h) = &host {
                    let mut mem = family_memory().lock().unwrap();
                    if mem.len() > 256 {
                        mem.clear();
                    }
                    mem.insert(h.clone(), family);
                }
                return Ok(v);
            }
            Err(e) => {
                if !is_conn_layer_error(&e) {
                    return Err(e);
                }
                eprintln!("[BlankDown] 连接层错误（{e}），换 IP 族重试");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.expect("at least one attempt"))
}

/// 带明确超时的 Agent（Tracker 拉取/UA 测速用，不走缓存）：连接超时与总时限都封顶。
fn agent_timed_for_url(connect_secs: u64, global_secs: u64, url: &str) -> ureq::Agent {
    #[cfg(not(target_os = "android"))]
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    #[cfg(target_os = "android")]
    let tls = ureq::tls::TlsConfig::builder().build();
    let proxy_manual = app().settings.lock().unwrap().proxy_url.clone();
    let (proxy_url, _source) = effective_proxy_for_url(&proxy_manual, url);
    let mut builder = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(connect_secs)))
        .timeout_recv_response(Some(Duration::from_secs(global_secs)))
        .timeout_recv_body(Some(Duration::from_secs(global_secs)))
        .timeout_global(Some(Duration::from_secs(global_secs)))
        .max_redirects(10)
        .http_status_as_error(false)
        .tls_config(tls);
    // 必须显式设置（含 None）：ureq 默认自己读环境变量代理，
    // 不显式关掉的话 localhost/NO_PROXY 豁免会被它绕回去。
    builder = builder.proxy(
        if proxy_url.is_empty() { None } else { ureq::Proxy::new(&proxy_url).ok() });
    builder.build().into()
}

/// 测速选最快：5 个浏览器标识并行各拉 256KB 计时，选最快记住该站（7 天）。
/// 后台跑不阻塞开下，后续新连接用选定的标识。失败就保持原智能顺序。
fn ua_speed_test_pick(url: &str, headers: &[(String, String)]) {
    let settings = current_settings();
    let candidates = settings.ua_candidates(host_of(url).as_deref());
    if candidates.len() < 2 { return; }
    let (tx, rx) = std::sync::mpsc::channel::<(&'static str, f64)>();
    for (key, ua) in candidates {
        let tx = tx.clone();
        let url = url.to_string();
        let headers = headers.to_vec();
        std::thread::spawn(move || {
            let started = Instant::now();
            let ag = agent_timed_for_url(5, 8, &url);
            let mut req = ag.get(&url).header("User-Agent", ua.as_str())
                .header("Accept-Encoding", "identity").header("Range", "bytes=0-262143");
            for (k, v) in &headers { req = req.header(k.as_str(), v.as_str()); }
            if let Ok(resp) = req.call() {
                let status = resp.status().as_u16();
                if status == 206 || status == 200 {
                    let mut reader = resp.into_body().into_reader();
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut got: u64 = 0;
                    while got < 256 * 1024 {
                        match reader.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => got += n as u64,
                            Err(_) => break,
                        }
                    }
                    if got >= 64 * 1024 {
                        let secs = started.elapsed().as_secs_f64().max(0.001);
                        let _ = tx.send((key, got as f64 / secs));
                    }
                }
            }
        });
    }
    drop(tx);
    let mut best: Option<(&'static str, f64)> = None;
    while let Ok((key, score)) = rx.recv_timeout(Duration::from_secs(10)) {
        if best.map(|(_, b)| score > b).unwrap_or(true) { best = Some((key, score)); }
    }
    if let Some((key, _)) = best {
        remember_ua_speed_choice(url, key);
    }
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
    /// 限速值运行时改了就清掉旧预约：新限速立刻生效，不背旧债也不占旧便宜。
    fn reset(&self) {
        *self.slot.lock().unwrap() = Instant::now();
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
/// 全局限速的原子共享值（KB/s，0=不限，非零已钳到 ≥16）：设置改了原子替换，
/// 直链每个数据块读它，下载中改限速立刻生效，不用重启任务。
static GLOBAL_SPEED_LIMIT_KBPS: AtomicU64 = AtomicU64::new(0);
fn sync_global_speed_limit(kbps: u64) {
    let kbps = clamp_speed_limit_kbps(kbps);
    if GLOBAL_SPEED_LIMIT_KBPS.swap(kbps, Ordering::SeqCst) != kbps {
        global_limiter().reset();
    }
}
fn global_speed_limit_kbps() -> u64 {
    GLOBAL_SPEED_LIMIT_KBPS.load(Ordering::SeqCst)
}
fn rate_limit_task(task: &HttpTask, n: u64) {
    let wait_global = global_limiter().reserve(n, global_speed_limit_kbps());
    let wait_task = task.limiter.reserve(n, clamp_speed_limit_kbps(task.speed_limit_kbps.load(Ordering::SeqCst)));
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

/// 解析 Content-Range: bytes start-end/total（total 可为 *）。
fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let v = v.trim().strip_prefix("bytes ")?;
    let (range, total) = v.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((
        start.trim().parse().ok()?,
        end.trim().parse().ok()?,
        if total.trim() == "*" { None } else { Some(total.trim().parse().ok()?) },
    ))
}

/// 探测：先 HEAD（不消耗一次性链接），不行再 Range 0-0。
/// 智能 UA 依次试候选链，成功记住站点；单选只试选定的。
pub fn probe(url: &str, extra_headers: &[(String, String)]) -> Result<Probe, String> {
    probe_mode(url, extra_headers, false)
}
/// 只用 HEAD 探测（剪贴板用，不消耗一次性链接）；HEAD 不给结论时返回 Err 由调用方决定。
pub fn probe_head_only(url: &str, extra_headers: &[(String, String)]) -> Result<Probe, String> {
    probe_mode(url, extra_headers, true)
}
/// 探测结果缓存（60 秒）：剪贴板 HEAD 探过、恢复路径探过、跳过比大小探过的
/// 同一链接，紧接着的正式探测直接用结果，不再重复发请求等往返。
/// conclusive=false 表示只有 HEAD 结果且没确认 Range，正式探测可跳过 HEAD
/// 直接发 Range 核实。校验器最长旧 60 秒，下载段的 If-Range/响应校验仍会
/// 兜底检出换版，不靠探测这一份。
struct CachedProbe {
    at: Instant,
    probe: Probe,
    conclusive: bool,
}
fn probe_cache() -> &'static Mutex<std::collections::HashMap<String, CachedProbe>> {
    static CACHE: OnceLock<Mutex<std::collections::HashMap<String, CachedProbe>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}
fn probe_cache_key(url: &str, extra: &[(String, String)]) -> String {
    let mut key = url.to_string();
    for (k, v) in extra {
        key.push('\0');
        key.push_str(k);
        key.push('=');
        key.push_str(v);
    }
    key
}
const PROBE_CACHE_TTL: Duration = Duration::from_secs(60);
fn probe_cached(url: &str, extra: &[(String, String)]) -> Option<(Probe, bool)> {
    let key = probe_cache_key(url, extra);
    let mut cache = probe_cache().lock().unwrap();
    match cache.get(&key) {
        Some(c) if c.at.elapsed() < PROBE_CACHE_TTL => Some((c.probe.clone(), c.conclusive)),
        Some(_) => {
            cache.remove(&key);
            None
        }
        None => None,
    }
}
fn probe_store_cache(url: &str, extra: &[(String, String)], probe: &Probe, conclusive: bool) {
    let mut cache = probe_cache().lock().unwrap();
    cache.retain(|_, c| c.at.elapsed() < PROBE_CACHE_TTL);
    if cache.len() > 64 {
        cache.clear();
    }
    cache.insert(probe_cache_key(url, extra), CachedProbe {
        at: Instant::now(), probe: probe.clone(), conclusive,
    });
}
/// 探测超时封顶：连接最多 10 秒、等响应头最多 15 秒（用户设置更短时按设置）。
/// 探测只是补全信息，下载本体已乐观开下，不值得为它等几十秒。
fn probe_timeouts() -> (u64, u64) {
    let t = app().settings.lock().unwrap().connect_timeout_secs;
    (t.min(10), t.saturating_mul(2).clamp(5, 15))
}

fn probe_mode(url: &str, extra_headers: &[(String, String)], head_only: bool) -> Result<Probe, String> {
    let mut cached_head: Option<Probe> = None;
    if let Some((probe, conclusive)) = probe_cached(url, extra_headers) {
        if conclusive || head_only {
            return Ok(probe);
        }
        cached_head = Some(probe);
    }
    let settings = current_settings();
    let candidates = settings.ua_candidates(host_of(url).as_deref());
    let mut last_err = String::new();
    for (i, (key, ua)) in candidates.iter().enumerate() {
        match probe_once(url, extra_headers, ua, head_only, cached_head.clone()) {
            Ok(p) => {
                remember_ua_success(url, key);
                let conclusive = !head_only || (p.total.is_some() && p.range_ok);
                probe_store_cache(url, extra_headers, &p, conclusive);
                return Ok(p);
            }
            Err(e) => {
                // 只有像被 UA 拦的（401/403/405/406/429）才换下一个标识试，
                // 网络不通换 UA 也没用，不浪费时间挨个试
                let ua_blocked = ["401", "403", "405", "406", "429"].iter().any(|c| e.contains(c));
                last_err = e;
                if !ua_blocked || i + 1 >= candidates.len() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    }
    Err(last_err)
}

enum HeadOutcome {
    /// 大小和 Range 都确认了，不用再发 Range
    Conclusive(Probe),
    /// 有大小但没确认 Range（很多服务器 HEAD 不带 Accept-Ranges 却支持分段）
    Inconclusive(Probe),
    Failed(String),
}
fn probe_head(url: &str, extra: &[(String, String)], ua: &str) -> HeadOutcome {
    let result = call_with_family_fallback_timed(url, Some(probe_timeouts()), |ag| {
        let mut req = ag.head(url).header("User-Agent", ua).header("Accept-Encoding", "identity");
        for (k, v) in extra {
            req = req.header(k.as_str(), v.as_str());
        }
        req.call()
    });
    match result {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if status >= 400 {
                return HeadOutcome::Failed(format!("服务器返回 {status}，链接可能已失效或需要登录。"));
            }
            let h = resp.headers();
            let total = h.get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
            let range_ok = h
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.to_lowercase().contains("bytes"))
                .unwrap_or(false);
            let probe = Probe {
                total,
                range_ok,
                filename: filename_from(url, h),
                content_type: h.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string(),
                status,
                final_url: url.to_string(),
                validator: validator_from_response(h),
            };
            if total.is_some() && range_ok {
                HeadOutcome::Conclusive(probe)
            } else {
                HeadOutcome::Inconclusive(probe)
            }
        }
        Err(e) => HeadOutcome::Failed(friendly_http_error(&e)),
    }
}
fn probe_range(url: &str, extra: &[(String, String)], ua: &str) -> Result<Probe, String> {
    let result = call_with_family_fallback_timed(url, Some(probe_timeouts()), |ag| {
        let mut req = ag.get(url).header("User-Agent", ua).header("Accept-Encoding", "identity").header("Range", "bytes=0-0");
        for (k, v) in extra {
            req = req.header(k.as_str(), v.as_str());
        }
        req.call()
    });
    let mut resp = result.map_err(|e| friendly_http_error(&e))?;
    let status = resp.status().as_u16();
    let h = resp.headers().clone();
    let ct = h.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let filename = filename_from(url, &h);
    let validator = validator_from_response(&h);
    if status == 206 {
        // 校验 Content-Range 真的是从 0 开始，假 206 不当支持分段
        let cr = h.get("content-range").and_then(|v| v.to_str().ok()).and_then(parse_content_range);
        let _ = resp.body_mut().read_to_vec();
        return match cr {
            Some((0, _, total)) => Ok(Probe { total, range_ok: true, filename, content_type: ct, status, final_url: url.to_string(), validator }),
            _ => Ok(Probe { total: None, range_ok: false, filename, content_type: ct, status, final_url: url.to_string(), validator }),
        };
    }
    if status == 200 {
        let total = h.get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
        // 不读 body，避免把整个文件下下来；直接丢弃连接
        return Ok(Probe { total, range_ok: false, filename, content_type: ct, status, final_url: url.to_string(), validator });
    }
    Err(format!("服务器返回 {status}，链接可能已失效或需要登录。可以复制链接到浏览器确认能下，再手动粘贴添加。"))
}

/// HEAD 先行（不消耗一次性链接）；HEAD 250ms 还没回来就并行发 Range 竞速，
/// 谁先给结论用谁，不再串行等两个往返。HEAD 快速返回但没确认 Range 时
/// 照旧补 Range 核实，失败回落 HEAD 结果，不把能下的链接探死。
fn probe_once(url: &str, extra: &[(String, String)], ua: &str, head_only: bool, cached_head: Option<Probe>) -> Result<Probe, String> {
    if let Some(head) = cached_head {
        return match probe_range(url, extra, ua) {
            Ok(p) => Ok(p),
            Err(_) => Ok(head),
        };
    }
    if head_only {
        return match probe_head(url, extra, ua) {
            HeadOutcome::Conclusive(p) | HeadOutcome::Inconclusive(p) => Ok(p),
            HeadOutcome::Failed(e) => Err(e),
        };
    }
    let (head_tx, head_rx) = std::sync::mpsc::channel::<HeadOutcome>();
    {
        let (url, extra, ua) = (url.to_string(), extra.to_vec(), ua.to_string());
        std::thread::spawn(move || {
            let _ = head_tx.send(probe_head(&url, &extra, &ua));
        });
    }
    let mut head_probe: Option<Probe> = None;
    let mut head_err: Option<String> = None;
    match head_rx.recv_timeout(Duration::from_millis(250)) {
        Ok(HeadOutcome::Conclusive(p)) => return Ok(p),
        Ok(HeadOutcome::Inconclusive(p)) => head_probe = Some(p),
        Ok(HeadOutcome::Failed(e)) => head_err = Some(e),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // HEAD 慢：Range 并行竞速，先到先用；落败的请求后台自己收尾
            let (range_tx, range_rx) = std::sync::mpsc::channel::<Result<Probe, String>>();
            {
                let (url, extra, ua) = (url.to_string(), extra.to_vec(), ua.to_string());
                std::thread::spawn(move || {
                    let _ = range_tx.send(probe_range(&url, &extra, &ua));
                });
            }
            let mut range_result: Option<Result<Probe, String>> = None;
            loop {
                if range_result.is_none() {
                    match range_rx.recv_timeout(Duration::from_millis(20)) {
                        Ok(r) => {
                            if r.is_ok() {
                                return r;
                            }
                            range_result = Some(r);
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            range_result = Some(Err("探测中断".into()));
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
                if head_probe.is_none() && head_err.is_none() {
                    match head_rx.recv_timeout(Duration::from_millis(20)) {
                        Ok(HeadOutcome::Conclusive(p)) => return Ok(p),
                        Ok(HeadOutcome::Inconclusive(p)) => head_probe = Some(p),
                        Ok(HeadOutcome::Failed(e)) => head_err = Some(e),
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            head_err = Some("探测中断".into());
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
                if range_result.is_some() && (head_probe.is_some() || head_err.is_some()) {
                    break;
                }
            }
            return match (range_result, head_probe) {
                (Some(Ok(p)), _) => Ok(p),
                (_, Some(p)) => Ok(p),
                (Some(Err(e)), None) => Err(e),
                _ => Err(head_err.unwrap_or_else(|| "探测失败".into())),
            };
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            head_err = Some("探测中断".into());
        }
    }
    let _ = &head_err; // HEAD 失败原因只作竞速兜底，串行路径以 Range 结果为准
    match probe_range(url, extra, ua) {
        Ok(p) => Ok(p),
        Err(e) => match head_probe {
            Some(p) => Ok(p),
            None => Err(e),
        },
    }
}

fn friendly_http_error(e: &ureq::Error) -> String {
    // 日志/报错脱敏：链接可能带一次性 token，不原样带出
    let raw = e.to_string();
    let mut s = String::with_capacity(raw.len());
    let mut rest = raw.as_str();
    loop {
        let pos = ["http://", "https://", "magnet:?"].iter().filter_map(|p| rest.find(p)).min();
        match pos {
            Some(i) => {
                s.push_str(&rest[..i]);
                s.push_str("[链接]");
                let after = &rest[i..];
                let end = after.find(|c: char| c.is_whitespace() || c == '"' || c == '\'').unwrap_or(after.len());
                rest = &after[end..];
            }
            None => {
                s.push_str(rest);
                break;
            }
        }
    }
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
/// v0.2.8 智能模式活跃连接保底：至少 8 条（线程上限更低时按上限；
/// 429/503 记下的域名并发上限 conn_cap 更低时按 conn_cap，conn_cap=0 表示无上限）。
fn smart_floor(threads: usize, conn_cap: usize) -> usize {
    let floor = threads.clamp(1, 128).min(8);
    if conn_cap > 0 { floor.min(conn_cap).max(1) } else { floor }
}
/// 本次运行初始放行 worker 数：smart 直接按保底起步（旧版自动模式先放 4、
/// 等 800ms 采样才托回保底 8，起步爬坡白慢一截；保底本来就是平台期下限，
/// 提前 800ms 到保底不增加稳态并发，429/503 仍由 conn_cap 与采样压制）。
/// max/fixed 铺满上限（fixed 实际派工再按段数收）。
fn initial_allowed_workers(segment_mode: &str, cap: usize) -> usize {
    if segment_mode == "smart" { smart_floor(cap, 0) } else { cap.max(1) }
}
/// smart 模式 worker 是否该回收退出：调度派 allowed+1 个（含 1 个备用
/// 偷段/救援位，下标 allowed），所以下标 > allowed 才退出。
/// 旧版写 >= allowed，备用位一进场就退出、调度每 150ms 反复重生它，
/// 慢段救援/尾部抢占实际上一直没有备用连接可用。
fn smart_worker_should_exit(index: usize, allowed: usize) -> bool {
    index > allowed.max(1)
}
/// 智能模式每轮采样后的放行数：涨速往上限爬；平台期/掉速回收不低于保底；
/// 连续重试报错可临时降到保底以下，错误一消失（哪怕只是平台期）立刻托回保底。
/// v0.2.9 智能选择线程时的连接上限天花板：自动模式 64，手动按用户设的。
fn effective_cap(settings: &Settings) -> usize {
    if settings.threads_auto { 16 } else { settings.threads.clamp(1, 128) }
}
fn smart_next_allowed(allowed: usize, floor: usize, cap_eff: usize, retrying: bool, speed: f64, speed_ema: Option<f64>) -> usize {
    let cap = cap_eff.max(1);
    let floor = floor.min(cap).max(1);
    if retrying {
        return allowed.saturating_sub(1).max(1).min(cap);
    }
    let next = if speed > 0.0 && speed_ema.map(|p| speed > p * 1.02).unwrap_or(true) {
        allowed + (allowed / 2).max(1)
    } else if speed_ema.map(|p| speed < p * 0.85).unwrap_or(false) && allowed > floor {
        allowed - 1
    } else {
        allowed
    };
    next.max(floor).min(cap)
}
/// 初始段数：smart 按大小温和切（之后自适应放行连接+动态切分），
/// max 铺满 min(线程, 大小/最小段)，fixed 按用户段数切。
fn initial_segments(total: u64, threads: usize, mode: &str, fixed_segments: usize) -> usize {
    let threads = threads.clamp(1, 128);
    let n = match mode {
        "max" => threads.min((total / MIN_SPLIT_MAX).max(1) as usize),
        "fixed" => fixed_segments.clamp(1, 128).min(total.max(1) as usize),
        _ => {
            // v0.2.7 去封顶：旧档位把 13.5MB 封死 8 段、连接被段数封顶涨不上去。
            // 初始段数 = min(线程上限, 大小/256KB)，连接放行仍由爬坡控制，不盲目开满。
            threads.min((total / (256 * 1024)).max(1) as usize)
        }
    };
    n.max(1)
}
/// 已下 done 字节的初始单段切成 n 段：返回 (第一段新 end, 其余段的 [start,end) 列表)，总段数恰好 n。
fn plan_segment_bounds(total: u64, done: u64, n: usize) -> (u64, Vec<(u64, u64)>) {
    if n <= 1 || done >= total {
        return (total, Vec::new());
    }
    let chunk = (total - done).div_ceil(n as u64).max(1);
    let first_end = (done + chunk).min(total);
    let mut rest = Vec::new();
    let remaining = total - first_end;
    let parts = (n - 1) as u64;
    if remaining > 0 && parts > 0 {
        let c = remaining.div_ceil(parts).max(1);
        let mut start = first_end;
        while start < total && (rest.len() as u64) < parts {
            let end = (start + c).min(total);
            rest.push((start, end));
            start = end;
        }
        // 舍入导致段数不足时把最后一段再对半切补齐（fixed 模式段数要准）
        while rest.len() + 1 < n {
            let Some(&(ls, le)) = rest.last() else { break };
            if le - ls < 2 {
                break;
            }
            let mid = ls + (le - ls) / 2;
            let last = rest.len() - 1;
            rest[last] = (ls, mid);
            rest.push((mid, le));
        }
    }
    (first_end, rest)
}

#[derive(Serialize, Deserialize)]
struct Sidecar {
    url: String,
    total: u64,
    segments: Vec<(u64, u64, u64)>, // start, end, done
    #[serde(default)]
    validator_value: Option<String>, // 与 .part 已存字节同源的校验器
    #[serde(default)]
    validator_is_etag: bool,
}

fn save_sidecar(task: &HttpTask) {
    let path = task.path.lock().unwrap().clone();
    if let Some(path) = path {
        let segs: Vec<(u64, u64, u64)> = task
            .segments
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !s.duplicate_tail.load(Ordering::SeqCst) || s.tail_settled.load(Ordering::SeqCst))
            .map(|s| (s.start, s.end.load(Ordering::SeqCst), s.done.load(Ordering::SeqCst)))
            .collect();
        let validator = task.validator.lock().unwrap().clone();
        let sc = Sidecar { url: task.url.clone(), total: task.total.load(Ordering::SeqCst), segments: segs,
            validator_value: validator.as_ref().map(|v| v.value.clone()),
            validator_is_etag: validator.as_ref().map(|v| v.is_etag).unwrap_or(false) };
        if let Ok(t) = serde_json::to_string(&sc) {
            // 内容没变不写：重试停滞/等连接时 saver 每 2 秒照样 fsync 是白耗闪存。
            // 按 sidecar 路径记上次文本；完成删 sidecar 前 saver 已停，不会误跳过重建。
            static LAST: OnceLock<Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
            let file = task.sidecar_file(&path);
            let key = file.to_string_lossy().into_owned();
            let mut last = LAST.get_or_init(|| Mutex::new(std::collections::HashMap::new())).lock().unwrap();
            if last.get(&key).map(|v| v.as_str()) == Some(t.as_str()) && file.exists() {
                return;
            }
            if atomic_write(&file, &t).is_ok() {
                if last.len() > 128 {
                    last.clear();
                }
                last.insert(key, t);
            }
        }
    }
}

/// 建任务选项：单独保存目录 / 单任务限速 / 定时开始（unix 秒，0或已过=立刻）。
#[derive(Clone, Default)]
pub struct AddOptions {
    pub save_dir: Option<String>,
    pub speed_limit_kbps: u64,
    pub scheduled_at: u64,
    pub expected_sha256: Option<String>, // 预期 SHA-256（64 位十六进制），下完对照
    // v0.2.11 用户点「仍然下载/再下一份」：不删旧任务旧文件，新建任务，
    // 文件名冲突强制自动加后缀（无视同名 overwrite/skip 设置）。
    pub allow_duplicate: bool,
}
/// 校验并规范化预期哈希：必须是 64 位十六进制，统一小写。
fn normalize_expected_hash(s: &str) -> Option<String> {
    let s = s.trim().to_lowercase();
    (s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())).then_some(s)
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
    let id = alloc_task_id();
    let scheduled = opts.is_scheduled();
    let settings = current_settings();
    let name = filename_from(&url, &ureq::http::HeaderMap::new());
    let category = settings.match_category(&name).name;
    let task = Arc::new(HttpTask {
        id,
        name: Mutex::new(name),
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
        speed_limit_kbps: AtomicU64::new(clamp_speed_limit_kbps(opts.speed_limit_kbps)),
        scheduled_at: AtomicU64::new(if scheduled { opts.scheduled_at } else { 0 }),
        hash_sha256: Mutex::new(None),
        limiter: RateLimiter::new(),
        auto_retry_count: AtomicU32::new(0),
        next_retry_at: AtomicU64::new(0),
        expected_sha256: Mutex::new(opts.expected_sha256.as_deref().and_then(normalize_expected_hash)),
        active_connections: AtomicUsize::new(0),
        allowed_workers: AtomicUsize::new(1),
        segment_mode: Mutex::new(settings.segment_mode.clone()),
        threads_limit: AtomicUsize::new(settings.threads),
        category: Mutex::new(category),
        part_override: Mutex::new(None),
        sidecar_override: Mutex::new(None),
        conn_cap: AtomicUsize::new(0),
        force_new_copy: opts.allow_duplicate,
        resume_pending: AtomicBool::new(false),
        range_downgrade_pending: AtomicBool::new(false),
        sequential_mode: AtomicBool::new(false),
        slow_evictions: AtomicUsize::new(0),
        tail_steals: AtomicUsize::new(0),
        accounting: Mutex::new(()),
        validator: Mutex::new(None),
        validator_restarts: AtomicU32::new(0),
        file_changed_pending: AtomicBool::new(false),
        pending_validator: Mutex::new(None),
        pending_total: AtomicU64::new(0),
        no_validator_logged: AtomicBool::new(false),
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
    if let Some(h) = &opts.expected_sha256 {
        if normalize_expected_hash(h).is_none() {
            return Err("预期 SHA-256 格式不对（要 64 位十六进制），没有创建任务。".into());
        }
    }
    if !valid_download_link(link) {
        return Err("这不是有效的下载链接（要 http/https 直链或带哈希的磁力链接），没有创建任务。".into());
    }
    let app = app();
    let dup = if opts.allow_duplicate { None } else { app.tasks.lock().unwrap().iter().find_map(|e| {
        let (url, state, file_ok) = match &e.kind {
            TaskKind::Http(t) => (t.url.as_str(), *t.state.lock().unwrap(),
                t.path.lock().unwrap().as_ref().map(|p| p.exists()).unwrap_or(false)),
            TaskKind::Torrent(t) => (t.url.as_str(), *t.state.lock().unwrap(), true),
        };
        if url == link && (matches!(state, TaskState::Downloading | TaskState::Probing | TaskState::Queued | TaskState::Scheduled)
            || (state == TaskState::Done && file_ok)) {
            Some((e.id, state))
        } else { None }
    }) };
    if let Some((dup_id, st)) = dup {
        let msg = if st == TaskState::Done {
            format!("这个链接已经下过了（任务 {dup_id}），文件就在下载目录里，没有重复创建任务。想再下一份点「再下一份」，旧任务和旧文件都保留。")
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

/// 正在占同时任务名额的任务数：直链运行中 + 种子探测/下载中（做种不占）。
fn active_download_count() -> usize {
    active_download_count_excluding(0)
}
fn active_download_count_excluding(exclude_id: u64) -> usize {
    app().tasks.lock().unwrap().iter().filter(|e| e.id != exclude_id).filter(|e| match &e.kind {
        TaskKind::Http(t) => t.running.load(Ordering::SeqCst),
        TaskKind::Torrent(t) => matches!(*t.state.lock().unwrap(), TaskState::Probing | TaskState::Downloading),
    }).count()
}

fn spawn_http(task: Arc<HttpTask>) {
    if task.running.load(Ordering::SeqCst) {
        return;
    }
    if *task.state.lock().unwrap() == TaskState::Scheduled && task.scheduled_at.load(Ordering::SeqCst) > now_unix() {
        return;
    }
    // 同时下载任务数上限（直链+种子合计）：超出的排队等
    let limit = current_settings().max_concurrent;
    if active_download_count() >= limit {
        task.paused.store(false, Ordering::SeqCst);
        task.clock.stop();
        *task.state.lock().unwrap() = TaskState::Queued;
        save_tasks();
        return;
    }
    if task.running.swap(true, Ordering::SeqCst) {
        return;
    }
    task.paused.store(false, Ordering::SeqCst);
    task.failed.store(false, Ordering::SeqCst);
    task.clock.start();
    std::thread::spawn(move || {
        run_http(&task);
        task.clock.stop();
        task.running.store(false, Ordering::SeqCst);
        save_tasks();
        promote_queued();
    });
}

fn promote_queued() {
    let limit = current_settings().max_concurrent;
    let queued: Vec<Arc<TaskEntry>> = app().tasks.lock().unwrap().iter()
        .filter(|e| match &e.kind {
            TaskKind::Http(t) => *t.state.lock().unwrap() == TaskState::Queued,
            TaskKind::Torrent(t) => *t.state.lock().unwrap() == TaskState::Queued,
        }).cloned().collect();
    for entry in queued {
        if active_download_count() >= limit { break; }
        match &entry.kind {
            TaskKind::Http(t) => spawn_http(t.clone()),
            TaskKind::Torrent(t) => start_torrent(t.clone()),
        }
    }
}

/// 检出服务器文件换版：记下新校验器/新总长，停全部 worker，
/// 由调度循环在 worker 停稳后整份重下（只自动一次）或报错。先到者胜，防多 worker 叠加。
fn signal_file_changed(task: &HttpTask, observed: Option<Validator>, new_total: u64) {
    if task.file_changed_pending.swap(true, Ordering::SeqCst) {
        return;
    }
    *task.pending_validator.lock().unwrap() = observed;
    task.pending_total.store(new_total, Ordering::SeqCst);
    eprintln!("[BlankDown] 任务 {} 检出服务器文件已更新，停全部连接整份重下", task.id);
}

/// 响应校验器检查（206/200 写盘前必过）：不一致 = 换版，不写盘；
/// 还没字节时保存（与即将写入的字节同源）。返回 false 表示已检出换版、调用方停手。
fn check_response_validator(task: &HttpTask, headers: &ureq::http::HeaderMap, new_total: u64) -> bool {
    let observed = validator_from_response(headers);
    let decision = {
        let saved = task.validator.lock().unwrap();
        decide_validator(saved.as_ref(), observed.as_ref(),
                         task.downloaded.load(Ordering::SeqCst))
    };
    match decision {
        ValidatorDecision::Keep => true,
        ValidatorDecision::Capture => {
            *task.validator.lock().unwrap() = observed;
            save_tasks(); // 校验器立刻持久化，重启恢复续传仍能拦同大小换版
            true
        }
        ValidatorDecision::Changed => {
            signal_file_changed(task, observed, new_total);
            false
        }
    }
}

/// 换版落地：worker 全部停稳后调用。第一次自动整份顺序重下（旧字节全作废、
/// 不留前缀、新校验器这时才采用）；第二次再变停下报错防无限重下烧流量。
/// 返回 true 表示已重置可重新派工。
fn apply_file_change(task: &HttpTask, part: &Path) -> bool {
    task.file_changed_pending.store(false, Ordering::SeqCst);
    task.range_downgrade_pending.store(false, Ordering::SeqCst);
    if task.validator_restarts.load(Ordering::SeqCst) >= 1 {
        *task.pending_validator.lock().unwrap() = None; // 不采用新校验器，旧字节与旧校验器仍配对
        task.failed.store(true, Ordering::SeqCst);
        *task.error.lock().unwrap() = Some(
            "服务器文件又更新了，已停止下载，避免反复整份重下烧流量。确认链接没问题后点继续可重新下载。".into());
        eprintln!("[BlankDown] 任务 {} 文件第二次变化，停下报错", task.id);
        save_tasks();
        return false;
    }
    task.validator_restarts.fetch_add(1, Ordering::SeqCst);
    *task.validator.lock().unwrap() = task.pending_validator.lock().unwrap().take();
    let new_total = task.pending_total.swap(0, Ordering::SeqCst);
    task.total.store(new_total, Ordering::SeqCst);
    task.sequential_mode.store(true, Ordering::SeqCst); // 整份顺序下：带 If-Range 回 200 也可能是服务器不认 Range，顺序下两种都对
    task.range_mode.store(false, Ordering::SeqCst);
    *task.segments.lock().unwrap() = vec![Arc::new(Segment::new(
        0, if new_total > 0 { new_total } else { u64::MAX }, 0))];
    task.segments_created.store(1, Ordering::SeqCst);
    task.downloaded.store(0, Ordering::SeqCst);
    task.conn_cap.store(1, Ordering::SeqCst);
    task.allowed_workers.store(1, Ordering::SeqCst);
    task.clear_error();
    *task.notice.lock().unwrap() = Some("服务器文件已更新，已重新下载".into());
    // 旧字节全部作废：截断临时文件，绝不保留旧前缀拼接
    if let Ok(f) = std::fs::File::create(part) {
        if new_total > 0 {
            let _ = f.set_len(new_total);
        }
    }
    if let Some(path) = task.path.lock().unwrap().clone() {
        let _ = std::fs::remove_file(task.sidecar_file(&path));
    }
    save_tasks();
    true
}

/// Range 降级落地：所有 worker 已停稳后调用。保留从 0 开始的连续前缀，
/// 其余分段成果丢弃（有洞不能拼），重置为单段顺序下载，后续只发普通 GET。
fn apply_range_downgrade(task: &HttpTask, part: &Path) {
    task.sequential_mode.store(true, Ordering::SeqCst);
    task.range_mode.store(false, Ordering::SeqCst);
    let total = task.total.load(Ordering::SeqCst);
    let prefix = {
        let segs = task.segments.lock().unwrap();
        let mut prefix = segs.iter()
            .filter(|x| x.start == 0 && !x.duplicate_tail.load(Ordering::SeqCst))
            .map(|x| x.done.load(Ordering::SeqCst).min(x.end.load(Ordering::SeqCst)))
            .max().unwrap_or(0);
        if total > 0 {
            prefix = prefix.min(total);
        }
        prefix
    };
    *task.segments.lock().unwrap() = vec![Arc::new(Segment::new(
        0, if total > 0 { total } else { u64::MAX }, prefix))];
    task.segments_created.store(1, Ordering::SeqCst);
    task.downloaded.store(prefix, Ordering::SeqCst);
    task.conn_cap.store(1, Ordering::SeqCst);
    task.allowed_workers.store(1, Ordering::SeqCst);
    task.range_downgrade_pending.store(false, Ordering::SeqCst);
    task.clear_error();
    if total > 0 {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(part) {
            let _ = f.set_len(total);
        }
    }
    if let Some(path) = task.path.lock().unwrap().clone() {
        let _ = std::fs::remove_file(task.sidecar_file(&path));
    }
}

fn run_http(task: &Arc<HttpTask>) {
    let app = app();
    let settings = app.settings.lock().unwrap().clone();
    // 本次运行的分段模式/连接上限快照（详情页下发真实值）
    *task.segment_mode.lock().unwrap() = settings.segment_mode.clone();
    task.threads_limit.store(effective_cap(&settings), Ordering::SeqCst);
    let initial_allowed = initial_allowed_workers(&settings.segment_mode, effective_cap(&settings));
    task.allowed_workers.store(initial_allowed.max(1), Ordering::SeqCst);
    let resumed = task.path.lock().unwrap().is_some()
        && (!task.segments.lock().unwrap().is_empty() || task.downloaded.load(Ordering::SeqCst) > 0);
    if !resumed {
        let rough_name = task.name.lock().unwrap().clone();
        let explicit = task.save_dir.lock().unwrap().clone();
        let dir = settings.resolve_save_dir(&rough_name, explicit.as_deref());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            *task.error.lock().unwrap() = Some(format!("建不了下载文件夹：{e}"));
            *task.state.lock().unwrap() = TaskState::Error;
            return;
        }
        // 跟随上次位置只记用户明确选的目录，分类目录不污染
        if let Some(d) = explicit.as_deref().map(|d| d.trim()).filter(|d| !d.is_empty()) {
            remember_last_save_dir(Path::new(d));
        }
        let candidate = dir.join(&rough_name);
        let has_sidecar = sidecar_path(&candidate).exists() || sidecar_path_for(&candidate, task.id).exists();
        let has_part = part_path(&candidate).exists() || part_path_for(&candidate, task.id).exists();
        if has_sidecar && has_part && !task.force_new_copy {
            if !resume_from_sidecar(task, &settings, &dir) {
                return;
            }
        } else {
            // 同名跳过先探测比大小：大小一致才跳过，不一致/探不到改名下
            let mut forced_path: Option<PathBuf> = None;
            if !task.force_new_copy && settings.file_exists == "skip" && candidate.exists() {
                let existing_len = std::fs::metadata(&candidate).map(|m| m.len()).unwrap_or(0);
                match probe(&task.url, &task.headers) {
                    Ok(p) if p.total == Some(existing_len) => {
                        task.total.store(existing_len, Ordering::SeqCst);
                        task.downloaded.store(existing_len, Ordering::SeqCst);
                        *task.path.lock().unwrap() = Some(candidate.clone());
                        *task.notice.lock().unwrap() = Some("文件已存在且大小一致，按设置跳过下载。".into());
                        task.finished_at.store(now_unix(), Ordering::SeqCst);
                        task.clear_error();
                        *task.state.lock().unwrap() = TaskState::Done;
                        save_tasks();
                        maybe_hash_check(task, &candidate);
                        return;
                    }
                    Ok(p) => forced_path = Some(unique_path_for(&dir, &rough_name, &task.url, p.total)),
                    Err(_) => forced_path = Some(unique_path_for(&dir, &rough_name, &task.url, None)),
                }
            }
            let path = match forced_path {
                Some(p) => p,
                None => match resolve_target(&dir, &rough_name, &task.url, None, if task.force_new_copy { "rename" } else { &settings.file_exists }) {
                    Target::Path(p) => p,
                    Target::Skip(p) => p,
                },
            };
            *task.path.lock().unwrap() = Some(path.clone());
            *task.segments.lock().unwrap() = vec![Arc::new(Segment::new(0, u64::MAX, 0))];
            task.segments_created.store(1, Ordering::SeqCst);
            let _ = std::fs::File::create(task.part_file(&path));
            let t2 = task.clone();
            let settings2 = settings.clone();
            std::thread::spawn(move || enrich_from_probe(&t2, settings2));
        }
    }
    *task.state.lock().unwrap() = TaskState::Downloading;
    task.clear_error();
    let path = task.path.lock().unwrap().clone().unwrap();
    // 旧版 .part 兼容：任务专属临时文件不在但旧的在，沿用旧的续传
    if task.part_override.lock().unwrap().is_none()
        && !part_path_for(&path, task.id).exists() && part_path(&path).exists() {
        *task.part_override.lock().unwrap() = Some(part_path(&path));
    }
    let part = task.part_file(&path);
    if resumed && !part.exists() {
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
        *task.segments.lock().unwrap() = vec![Arc::new(Segment::new(0, u64::MAX, task.downloaded.load(Ordering::SeqCst)))];
    }

    let saver_stop = Arc::new(AtomicBool::new(false));
    let saver_task = task.clone();
    let saver_stop2 = saver_stop.clone();
    let saver = std::thread::spawn(move || {
        // 100ms 切片睡、满 2 秒落一次盘：旧版一觉睡满 2 秒，收尾 join 时
        // 完成/暂停判定平均白等 1 秒（最长 2 秒）才往下走。
        let mut since_save = Duration::ZERO;
        while !saver_stop2.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
            since_save += Duration::from_millis(100);
            if since_save >= Duration::from_secs(2) {
                since_save = Duration::ZERO;
                if saver_task.range_mode.load(Ordering::SeqCst) && !saver_stop2.load(Ordering::SeqCst) {
                    save_sidecar(&saver_task);
                }
            }
        }
    });

    // worker 槽位管理：max 铺满、fixed 按段数、smart 分批放行（涨速才加、不涨/报错回收）
    let cap = effective_cap(&settings);
    // 域名并发上限（429/503 记住的，24 小时内生效）
    if task.sequential_mode.load(Ordering::SeqCst) {
        task.conn_cap.store(1, Ordering::SeqCst);
    } else if let Some(hc) = host_conn_cap(&settings, &task.url) {
        task.conn_cap.store(hc.min(cap), Ordering::SeqCst);
    }
    let mut slots: Vec<Option<std::thread::JoinHandle<()>>> = (0..cap).map(|_| None).collect();
    let mut allowed = initial_allowed.max(1);
    let mut sample_at = Instant::now();
    let mut sample_bytes = task.downloaded.load(Ordering::SeqCst);
    let mut speed_ema: Option<f64> = None; // 滑动平均，防抖动误回收
    'manage: loop {
    loop {
        // 暂停/取消/失败立刻停派工（旧版继续 respawn 立刻退出的 worker，状态迟迟不变）
        if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst)
            || task.failed.load(Ordering::SeqCst)
            || task.range_downgrade_pending.load(Ordering::SeqCst)
            || task.file_changed_pending.load(Ordering::SeqCst) {
            break;
        }
        // 所有段都下完就收尾：单连接/降级模式也要判，否则 worker 下完退出后
        // 调度循环反复重生 worker，任务卡在 downloading 不收尾（实测卡 46 秒+）。
        {
            let segs = task.segments.lock().unwrap();
            if !segs.is_empty() && segs.iter()
                .filter(|x| !x.cancelled.load(Ordering::SeqCst))
                .all(|x| x.remaining() == 0) {
                break;
            }
        }
        // 智能自适应：每 ~800ms 看总速度变化决定放行/回收
        if settings.segment_mode == "smart" && task.range_mode.load(Ordering::SeqCst)
            && sample_at.elapsed() >= Duration::from_millis(800) {
            let now = Instant::now();
            let bytes = task.downloaded.load(Ordering::SeqCst);
            let dt = now.duration_since(sample_at).as_secs_f64();
            let speed = bytes.saturating_sub(sample_bytes) as f64 / dt.max(0.001);
            let cap_eff = match task.conn_cap.load(Ordering::SeqCst) {
                0 => cap,
                c => cap.min(c),
            };
            let retrying = task.error.lock().unwrap().as_deref()
                .map(|e| e.contains("正在自动重试")).unwrap_or(false);
            // v0.2.8 保底 8 条：平台期/掉速不回收到保底以下，报错临时降、恢复托回
            let floor = smart_floor(cap, task.conn_cap.load(Ordering::SeqCst));
            allowed = smart_next_allowed(allowed, floor, cap_eff, retrying, speed, speed_ema);
            if speed > 0.0 {
                speed_ema = Some(match speed_ema { None => speed, Some(p) => p * 0.5 + speed * 0.5 });
            }
            task.allowed_workers.store(allowed, Ordering::SeqCst);
            sample_at = now;
            sample_bytes = bytes;
        }
        let cap_eff = match task.conn_cap.load(Ordering::SeqCst) {
            0 => cap,
            c => cap.min(c),
        };
        let desired = if !task.range_mode.load(Ordering::SeqCst) {
            1
        } else {
            match settings.segment_mode.as_str() {
                "max" => cap_eff,
                "fixed" => cap_eff.min(settings.fixed_segments),
                // 智能：放行数 + 1 个备用 worker 进场偷段/慢段救援（下完一段自动退出）
                _ => (allowed + 1).min(cap_eff),
            }.max(1)
        };
        for (idx, slot) in slots.iter_mut().enumerate() {
            if idx >= desired {
                break;
            }
            let need = slot.as_ref().map(|h| h.is_finished()).unwrap_or(true);
            if need {
                if let Some(h) = slot.take() {
                    let _ = h.join();
                }
                let task = task.clone();
                let part = part.clone();
                *slot = Some(std::thread::spawn(move || http_worker(&task, &part, idx)));
            }
        }
        let alive = slots.iter().any(|h| h.as_ref().map(|h| !h.is_finished()).unwrap_or(false));
        if !alive {
            break;
        }
        // 50ms 一轮：探测切段/放行涨连接后新 worker 最多晚 50ms 进场
        // （旧 150ms 起步多等一截）；每轮只是扫段表原子量，开销可忽略。
        std::thread::sleep(Duration::from_millis(50));
    }
    for slot in slots.iter_mut() {
        if let Some(h) = slot.take() {
            let _ = h.join();
        }
    }
    // 文件换版：worker 全部停稳后整份重下（只自动一次，第二次报错停下）
    if task.file_changed_pending.load(Ordering::SeqCst)
        && !task.paused.load(Ordering::SeqCst)
        && !task.cancelled.load(Ordering::SeqCst)
        && !task.failed.load(Ordering::SeqCst) {
        if apply_file_change(task, &part) {
            allowed = 1;
            sample_at = Instant::now();
            sample_bytes = 0;
            continue 'manage;
        }
        break 'manage;
    }
    // Range 降级：worker 全部停稳后重置单段顺序下，再重新派工
    if task.range_downgrade_pending.load(Ordering::SeqCst)
        && !task.paused.load(Ordering::SeqCst)
        && !task.cancelled.load(Ordering::SeqCst)
        && !task.failed.load(Ordering::SeqCst) {
        apply_range_downgrade(task, &part);
        allowed = 1;
        sample_at = Instant::now();
        sample_bytes = task.downloaded.load(Ordering::SeqCst);
        continue 'manage;
    }
    break 'manage;
    }
    saver_stop.store(true, Ordering::SeqCst);
    let _ = saver.join();

    if task.cancelled.load(Ordering::SeqCst) {
        return;
    }
    // 暂停收尾中点继续：resume 处理已把 paused 清掉，所以这里不能只看 paused，
    // 否则收尾走到完成判定把未下完误报「下载中断」。先认 resume_pending 重跑。
    if task.resume_pending.swap(false, Ordering::SeqCst)
        && !task.cancelled.load(Ordering::SeqCst) {
        task.paused.store(false, Ordering::SeqCst);
        run_http(task);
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
    let all_segments_done = task.segments.lock().unwrap().iter()
        .filter(|s| !s.cancelled.load(Ordering::SeqCst))
        .all(|s| s.remaining() == 0);
    // 未知总大小时只有干净收尾（段 end 被设为已下量）才算完成，中断不误判；
    // 已知总长也要所有段真下完才算完成，防计数误差留洞就改名交付
    let complete = !task.failed.load(Ordering::SeqCst) && all_segments_done
        && (total == 0 || downloaded >= total);
    if complete {
        let settings_now = current_settings();
        let mut final_path = path.clone();
        let mut skip_existing: Option<PathBuf> = None;
        if let Some(fname) = task.final_name.lock().unwrap().clone() {
            if fname != rough_name_of(&path) {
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
                match resolve_target(&dir, &fname, &task.url, if tot > 0 { Some(tot) } else { None }, if task.force_new_copy { "rename" } else { &settings_now.file_exists }) {
                    Target::Path(p) => final_path = p,
                    Target::Skip(p) => skip_existing = Some(p),
                }
                *task.name.lock().unwrap() = fname.clone();
                *task.category.lock().unwrap() = settings_now.match_category(&fname).name;
            }
        }
        if let Some(existing) = skip_existing {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(task.sidecar_file(&path));
            let len = std::fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
            task.total.store(len, Ordering::SeqCst);
            task.downloaded.store(len, Ordering::SeqCst);
            *task.path.lock().unwrap() = Some(existing.clone());
            *task.notice.lock().unwrap() = Some("文件已存在且大小一致，按设置跳过下载。".into());
            task.finished_at.store(now_unix(), Ordering::SeqCst);
            task.clear_error();
            *task.state.lock().unwrap() = TaskState::Done;
            save_tasks();
            maybe_hash_check(task, &existing);
            return;
        }
        match finalize_part(&part, &final_path, &task.url,
            if total > 0 { Some(total) } else { None }, if task.force_new_copy { "rename" } else { &settings_now.file_exists }) {
            Ok(actual) => {
                let _ = std::fs::remove_file(task.sidecar_file(&path));
                *task.path.lock().unwrap() = Some(actual.clone());
                if let Some(d) = task.save_dir.lock().unwrap().clone() {
                    remember_last_save_dir(Path::new(d.trim()));
                }
                task.finished_at.store(now_unix(), Ordering::SeqCst);
                task.clear_error(); // 完成标 Done 前清红字再存盘
                *task.state.lock().unwrap() = TaskState::Done;
                save_tasks();
                maybe_hash_check(task, &actual);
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

/// 后台探测补全：不阻塞已开始的下载。确认支持 Range 时按分段模式切段。
fn enrich_from_probe(task: &Arc<HttpTask>, settings: Settings) {
    let p = match probe(&task.url, &task.headers) {
        Ok(p) => p,
        Err(_) => return,
    };
    if task.cancelled.load(Ordering::SeqCst) {
        return;
    }
    // 探测校验器：还没字节时保存（与即将下的字节同源）；已有保存且不一致是换版证据，
    // 不默默覆盖，停全部 worker 整份重下。已有字节且没保存时不补存（来源不同等于没校验）。
    {
        let decision = {
            let saved = task.validator.lock().unwrap();
            decide_validator(saved.as_ref(), p.validator.as_ref(),
                             task.downloaded.load(Ordering::SeqCst))
        };
        match decision {
            ValidatorDecision::Capture => {
                *task.validator.lock().unwrap() = p.validator.clone();
                save_tasks();
            }
            ValidatorDecision::Changed => {
                signal_file_changed(task, p.validator.clone(), p.total.unwrap_or(0));
                return;
            }
            ValidatorDecision::Keep => {}
        }
    }
    *task.final_name.lock().unwrap() = Some(p.filename.clone());
    if *task.state.lock().unwrap() == TaskState::Downloading {
        *task.name.lock().unwrap() = p.filename.clone();
    }
    if let Some(total) = p.total {
        task.total.store(total, Ordering::SeqCst);
    }
    // 测速选最快（可选开关）：后台并行测，不阻塞已开始的下载，后续连接用最快的
    if let Some(total) = p.total {
        if ua_speed_test_needed(&settings, host_of(&task.url).as_deref(), total) {
            let url = task.url.clone();
            let headers = task.headers.clone();
            std::thread::spawn(move || ua_speed_test_pick(&url, &headers));
        }
    }
    match (p.total, p.range_ok) {
        (Some(total), true) => {
            // 已降级单连接的任务绝不再切段（探测说支持 Range、实际分段回 200 的撒谎服务器）
            if task.sequential_mode.load(Ordering::SeqCst)
                || task.range_downgrade_pending.load(Ordering::SeqCst) {
                return;
            }
            let n = initial_segments(total, effective_cap(&settings), &settings.segment_mode, settings.fixed_segments);
            if n > 1 {
                let mut segs = task.segments.lock().unwrap();
                if task.sequential_mode.load(Ordering::SeqCst)
                    || task.range_downgrade_pending.load(Ordering::SeqCst) {
                    return;
                }
                if segs.len() == 1 && segs[0].start == 0 {
                    let done = segs[0].done.load(Ordering::SeqCst);
                    if done < total {
                        let (first_end, rest) = plan_segment_bounds(total, done, n);
                        segs[0].end.store(first_end, Ordering::SeqCst);
                        for (start, end) in rest {
                            segs.push(Arc::new(Segment::new(start, end, 0)));
                        }
                        task.segments_created.store(segs.len(), Ordering::SeqCst);
                        drop(segs);
                        if let Some(path) = task.path.lock().unwrap().clone() {
                            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(task.part_file(&path)) {
                                let _ = f.set_len(total);
                            }
                        }
                        task.range_mode.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        _ => {
            if !p.range_ok && !task.sequential_mode.load(Ordering::SeqCst) {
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
    let sidecar_file = [sidecar_path_for(&candidate, task.id), sidecar_path(&candidate)]
        .into_iter().find(|f| f.exists());
    let part_file = [part_path_for(&candidate, task.id), part_path(&candidate)]
        .into_iter().find(|f| f.exists());
    if let (Some(total), Some(sidecar_file), Some(part_file)) = (p.total, sidecar_file.clone(), part_file.clone()) {
        if let Some(text) = read_with_bak(&sidecar_file) {
        if let Ok(sc) = serde_json::from_str::<Sidecar>(&text) {
            // sidecar 校验器与 .part 字节同源：先装回任务，再与探测比对
            let sc_validator = sc.validator_value.clone().map(|value| Validator {
                value, is_etag: sc.validator_is_etag });
            if let Some(sv) = &sc_validator {
                *task.validator.lock().unwrap() = Some(sv.clone());
            }
            let validator_changed = decide_validator(
                sc_validator.as_ref(), p.validator.as_ref(), 1) == ValidatorDecision::Changed;
            if validator_changed {
                // 同大小换版：旧 .part 全部作废，下面按新任务整份下，留可见提示
                *task.validator.lock().unwrap() = p.validator.clone();
                task.validator_restarts.store(1, Ordering::SeqCst);
                *task.notice.lock().unwrap() = Some("服务器文件已更新，已重新下载".into());
                eprintln!("[BlankDown] 任务 {} 恢复时检出服务器文件已更新，整份重下", task.id);
            } else if sc.url == task.url && sc.total == total {
                task.total.store(total, Ordering::SeqCst);
                let segs: Vec<Arc<Segment>> = sc
                    .segments
                    .iter()
                    .map(|&(start, end, done)| Arc::new(Segment::new(start, end, done)))
                    .collect();
                task.downloaded.store(segs.iter().map(|s| s.done.load(Ordering::SeqCst)).sum(), Ordering::SeqCst);
                task.segments_created.store(segs.len(), Ordering::SeqCst);
                *task.segments.lock().unwrap() = segs;
                *task.path.lock().unwrap() = Some(candidate);
                *task.part_override.lock().unwrap() = Some(part_file);
                *task.sidecar_override.lock().unwrap() = Some(sidecar_file);
                task.range_mode.store(true, Ordering::SeqCst);
                return true;
            }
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
            *task.notice.lock().unwrap() = Some("文件已存在且大小一致，按设置跳过下载。".into());
            task.finished_at.store(now_unix(), Ordering::SeqCst);
            task.clear_error();
            *task.state.lock().unwrap() = TaskState::Done;
            save_tasks();
            maybe_hash_check(task, &existing);
            return false;
        }
    };
    if let Some(total) = p.total {
        task.total.store(total, Ordering::SeqCst);
    }
    *task.path.lock().unwrap() = Some(path.clone());
    *task.segments.lock().unwrap() = vec![Arc::new(Segment::new(0, p.total.unwrap_or(u64::MAX), 0))];
    task.segments_created.store(1, Ordering::SeqCst);
    let _ = std::fs::File::create(task.part_file(&path));
    if p.range_ok && p.total.is_some() {
        let t2 = task.clone();
        let settings2 = settings.clone();
        std::thread::spawn(move || enrich_from_probe(&t2, settings2));
    }
    true
}

/// 找一段来下：先找没人下的；最后 2% 且剩余分段≤空闲连接时尾部抢占最慢段；
/// smart/max 没有就慢段救援拆分/把剩余最大的一段切一半（work stealing），
/// fixed 模式段数固定不切（尾部抢占除外，它不改变段的覆盖范围）。
/// 最小段：smart 192KB、max 96KB。
fn claim_segment(task: &HttpTask, worker_index: usize) -> Option<Arc<Segment>> {
    if task.range_downgrade_pending.load(Ordering::SeqCst)
        || task.file_changed_pending.load(Ordering::SeqCst) {
        return None; // 正在降级/换版重下，别再派新段
    }
    let mut segs = task.segments.lock().unwrap();
    for s in segs.iter() {
        if s.remaining() > 0 && !s.active.load(Ordering::SeqCst)
            && !s.cancelled.load(Ordering::SeqCst)
        {
            // 慢连接刚被剔除的段短暂避开原 worker，让空闲连接优先接手
            if s.avoid_worker.load(Ordering::SeqCst) == worker_index {
                if let Some(until) = *s.avoid_until.lock().unwrap() {
                    if Instant::now() < until {
                        continue;
                    }
                }
            }
            s.active.store(true, Ordering::SeqCst);
            return Some(s.clone());
        }
    }
    let mode = task.segment_mode.lock().unwrap().clone();
    // ---- 尾部抢占（endgame）：空闲连接重复抢最慢段的尾部，先完成者胜、另一条取消 ----
    if task.range_mode.load(Ordering::SeqCst) && !task.sequential_mode.load(Ordering::SeqCst) {
        let total = task.total.load(Ordering::SeqCst);
        let downloaded = task.downloaded.load(Ordering::SeqCst);
        let remaining_segments = segs.iter()
            .filter(|x| x.remaining() > 0 && !x.duplicate_tail.load(Ordering::SeqCst)
                && !x.cancelled.load(Ordering::SeqCst))
            .count();
        let active_segments = segs.iter()
            .filter(|x| x.active.load(Ordering::SeqCst) && x.remaining() > 0)
            .count();
        let desired = if mode == "smart" {
            // 调度循环智能模式实际派 allowed+1 个 worker（含备用偷段位）
            (task.allowed_workers.load(Ordering::SeqCst).max(1) + 1)
                .min(task.threads_limit.load(Ordering::SeqCst).max(1))
        } else if mode == "fixed" {
            let total_segs = segs.iter()
                .filter(|x| !x.duplicate_tail.load(Ordering::SeqCst)).count();
            task.threads_limit.load(Ordering::SeqCst).max(1).min(total_segs.max(1))
        } else {
            task.threads_limit.load(Ordering::SeqCst).max(1)
        };
        let idle_connections = desired.saturating_sub(active_segments);
        // 最慢的活跃段（速度最低；都没速度数据时剩余最大者）
        let mut slowest: Option<Arc<Segment>> = None;
        let mut slowest_key: Option<(u64, std::cmp::Reverse<u64>)> = None;
        for x in segs.iter() {
            if !x.active.load(Ordering::SeqCst) || x.duplicate_tail.load(Ordering::SeqCst)
                || x.end.load(Ordering::SeqCst) == u64::MAX || x.remaining() == 0 {
                continue;
            }
            let key = (x.rate_bps.load(Ordering::SeqCst), std::cmp::Reverse(x.remaining()));
            if slowest_key.map(|k| key < k).unwrap_or(true) {
                slowest_key = Some(key);
                slowest = Some(x.clone());
            }
        }
        if let Some(x) = slowest {
            let already = segs.iter().any(|d| {
                d.duplicate_tail.load(Ordering::SeqCst) && !d.tail_settled.load(Ordering::SeqCst)
                    && !d.cancelled.load(Ordering::SeqCst) && d.remaining() > 0
                    && d.duplicate_of.lock().unwrap().as_ref()
                        .and_then(|w| w.upgrade())
                        .map(|o| Arc::ptr_eq(&o, &x)).unwrap_or(false)
            });
            if should_tail_steal(downloaded, total, remaining_segments, idle_connections,
                                 x.remaining(), already,
                                 x.tail_steal_count.load(Ordering::SeqCst)) {
                let cur_end = x.end.load(Ordering::SeqCst);
                let pos = x.start + x.done.load(Ordering::SeqCst);
                // 从该段已下位置之后再切一刀：重复段下尾部一半，原段继续下，
                // 谁先覆盖完尾部谁胜，另一条取消（结算见 settle_tail_steal）。
                let split = pos + (cur_end - pos) / 2;
                if split > pos && split < cur_end {
                    let dup = Arc::new(Segment::new(split, cur_end, 0));
                    dup.duplicate_tail.store(true, Ordering::SeqCst);
                    *dup.duplicate_of.lock().unwrap() = Some(Arc::downgrade(&x));
                    dup.active.store(true, Ordering::SeqCst);
                    x.tail_steal_count.fetch_add(1, Ordering::SeqCst);
                    task.tail_steals.fetch_add(1, Ordering::SeqCst);
                    segs.push(dup.clone());
                    return Some(dup);
                }
            }
        }
    }
    if mode == "fixed" || segs.len() >= 1024 {
        return None;
    }
    // 尾段最小拆分 64KB：剩余总量不大时放宽，治卡 99% 一段拖尾
    let total_remaining: u64 = segs.iter()
        .filter(|x| !x.duplicate_tail.load(Ordering::SeqCst) || x.tail_settled.load(Ordering::SeqCst))
        .map(|x| x.remaining()).sum();
    let min_split = if mode == "max" { MIN_SPLIT_MAX }
        else if total_remaining <= 4 * MIN_SPLIT { 64 * 1024 }
        else { MIN_SPLIT };
    // 慢段救援优先：活跃段速度低于中位数 40% 且拖尾超 10 秒，对半分给空闲 worker
    {
        let rates: Vec<u64> = segs.iter()
            .filter(|x| x.active.load(Ordering::SeqCst) && x.remaining() > min_split)
            .map(|x| x.rate_bps.load(Ordering::SeqCst)).filter(|r| *r > 0).collect();
        let median = median_u64(rates);
        let mut rescue: Option<Arc<Segment>> = None;
        let mut worst_eta = 0.0f64;
        for x in segs.iter() {
            if !x.active.load(Ordering::SeqCst) || x.end.load(Ordering::SeqCst) == u64::MAX { continue; }
            if x.duplicate_tail.load(Ordering::SeqCst) && !x.tail_settled.load(Ordering::SeqCst) { continue; }
            let rem = x.remaining();
            if rem <= min_split { continue; }
            let rate = x.rate_bps.load(Ordering::SeqCst);
            let since = x.last_rescue.lock().unwrap().map(|t| t.elapsed().as_secs());
            if should_rescue(rate, median, rem, since) {
                let eta = rem as f64 / rate as f64;
                if eta > worst_eta { worst_eta = eta; rescue = Some(x.clone()); }
            }
        }
        if let Some(x) = rescue {
            let cur_end = x.end.load(Ordering::SeqCst);
            let pos = x.start + x.done.load(Ordering::SeqCst);
            let split = pos + (cur_end - pos) / 2;
            if split > pos && split < cur_end {
                x.end.store(split, Ordering::SeqCst);
                *x.last_rescue.lock().unwrap() = Some(Instant::now());
                let new_seg = Arc::new(Segment::new(split, cur_end, 0));
                new_seg.active.store(true, Ordering::SeqCst);
                segs.push(new_seg.clone());
                task.segments_created.fetch_add(1, Ordering::SeqCst);
                return Some(new_seg);
            }
        }
    }
    let mut best: Option<Arc<Segment>> = None;
    let mut best_rem = min_split;
    for s in segs.iter() {
        if s.duplicate_tail.load(Ordering::SeqCst) && !s.tail_settled.load(Ordering::SeqCst) { continue; }
        let rem = s.remaining();
        if rem > best_rem && s.end.load(Ordering::SeqCst) != u64::MAX {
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
            let new_seg = Arc::new(Segment::new(split, cur_end, 0));
            new_seg.active.store(true, Ordering::SeqCst);
            segs.push(new_seg.clone());
            task.segments_created.fetch_add(1, Ordering::SeqCst);
            return Some(new_seg);
        }
    }
    None
}

/// 尾部抢占结算：重复段先下完尾部时调用。原段收缩到重复段起点（已越过起点的
/// 原段连接随即因 pos>=end 取消），任务已下量只补记原段还没下到的那部分，
/// 重叠字节不重复计数。重复段之后按普通段对待（sidecar/恢复覆盖范围正确）。
fn settle_tail_steal(task: &HttpTask, dup: &Segment) {
    if dup.tail_settled.swap(true, Ordering::SeqCst) {
        return;
    }
    let orig = dup.duplicate_of.lock().unwrap().as_ref().and_then(|w| w.upgrade());
    let Some(orig) = orig else { return };
    let _guard = task.accounting.lock().unwrap();
    let dup_end = dup.end.load(Ordering::SeqCst);
    let orig_pos = orig.start + orig.done.load(Ordering::SeqCst);
    let credit = dup_end.saturating_sub(orig_pos.max(dup.start));
    if credit > 0 {
        task.downloaded.fetch_add(credit, Ordering::SeqCst);
    }
    // 原段收缩到重复段起点；done 超出新终点的部分封顶，防恢复时重复计数
    if orig.end.load(Ordering::SeqCst) > dup.start {
        orig.end.store(dup.start, Ordering::SeqCst);
    }
    let cap = orig.end.load(Ordering::SeqCst).saturating_sub(orig.start);
    if orig.done.load(Ordering::SeqCst) > cap {
        orig.done.store(cap, Ordering::SeqCst);
    }
}

/// 原段先完成时取消抢它尾部的重复段（先到者胜，另一条取消）。
fn cancel_tail_duplicates(task: &HttpTask, orig: &Arc<Segment>) {
    let segs = task.segments.lock().unwrap();
    for d in segs.iter() {
        if d.duplicate_tail.load(Ordering::SeqCst) && !d.tail_settled.load(Ordering::SeqCst)
            && d.duplicate_of.lock().unwrap().as_ref().and_then(|w| w.upgrade())
                .map(|o| Arc::ptr_eq(&o, orig)).unwrap_or(false)
        {
            d.cancelled.store(true, Ordering::SeqCst);
        }
    }
}

fn http_worker(task: &Arc<HttpTask>, part: &Path, index: usize) {
    let file = match std::fs::OpenOptions::new().write(true).open(part) {
        Ok(f) => f,
        Err(e) => {
            *task.error.lock().unwrap() = Some(format!("打不开临时文件：{e}"));
            task.failed.store(true, Ordering::SeqCst);
            return;
        }
    };
    loop {
        if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst) || task.failed.load(Ordering::SeqCst) {
            return;
        }
        if task.range_downgrade_pending.load(Ordering::SeqCst)
            || task.file_changed_pending.load(Ordering::SeqCst) {
            return; // 降级/换版收尾中，调度循环会重新派工
        }
        // 403限连接/429/503 降并发后超出上限的 worker 退出，不抢段空转
        let cc = task.conn_cap.load(Ordering::SeqCst);
        if cc > 0 && index >= cc {
            return;
        }
        // 智能模式回收：超出放行数+备用位的 worker 下完手头段后退出
        if task.segment_mode.lock().unwrap().as_str() == "smart"
            && task.range_mode.load(Ordering::SeqCst)
            && smart_worker_should_exit(index, task.allowed_workers.load(Ordering::SeqCst)) {
            return;
        }
        let seg = match claim_segment(task, index) {
            Some(s) => s,
            None => {
                let all_done = task.segments.lock().unwrap().iter()
                    .filter(|s| !s.cancelled.load(Ordering::SeqCst))
                    .all(|s| s.remaining() == 0);
                if all_done {
                    return;
                }
                // 空闲 worker 100ms 轮询认领：慢段救援/尾部抢占条件一成立
                // 最多晚 100ms 接手（旧 200ms）；认领扫描是段表原子量，开销小。
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let ok = download_segment(task, &file, &seg, index);
        seg.active.store(false, Ordering::SeqCst);
        let is_dup = seg.duplicate_tail.load(Ordering::SeqCst);
        if seg.remaining() == 0 && !seg.cancelled.load(Ordering::SeqCst) {
            if is_dup {
                settle_tail_steal(task, &seg); // 重复段胜出：原段收缩取消
            } else {
                cancel_tail_duplicates(task, &seg); // 原段胜出：重复段取消
            }
        }
        if is_dup && !seg.tail_settled.load(Ordering::SeqCst) {
            // 重复段输了/失败了：从段表移除，不挡完成判定，也不拖垮整个任务
            if !ok {
                task.clear_error();
            }
            seg.cancelled.store(true, Ordering::SeqCst);
            task.segments.lock().unwrap().retain(|s| !Arc::ptr_eq(s, &seg));
            continue;
        }
        if !ok {
            task.failed.store(true, Ordering::SeqCst);
            return;
        }
    }
}

/// 段重试等待：基础间隔×连续失败次数，封顶 60 秒；间隔设 0 立刻重试。
fn retry_delay_secs(interval_secs: u64, attempt: u32) -> u64 {
    interval_secs.saturating_mul(attempt as u64).min(60)
}
/// 重试抖动（0–400ms）：断网/服务器抖动时多条连接同刻失败、按同间隔
/// 同刻重试会一波波齐步锤服务器；按段起点+次数错开，间隔设 0 时不加
/// （用户明确要立刻重试就立刻）。纯函数便于测试，不引入随机源。
fn retry_jitter_ms(seed: u64, attempt: u32) -> u64 {
    let mut x = seed ^ (attempt as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 32;
    x % 401
}
/// 429/503 后要不要把域名并发上限落盘记 24 小时、记多少。
/// 任务刚起步只有乐观首连接时 cur=1，减半得 1——那不是服务器给的上限证据，
/// 只是「还没来得及多开连接」，落盘记 cap=1 会让该域名 24 小时全单连接
/// （v0.2.14 全面测试实测：首请求 429 后 40MB 文件 26.7 秒 vs 正常 1.7 秒）。
/// cur<=2 不落盘、不设任务 conn_cap（本任务 allowed 照样减半+Retry-After 退避）；
/// cur 更大时减半但下限 2，同理不把瞬时低估记成 1。
fn rate_limit_persist_cap(cur: usize) -> Option<usize> {
    if cur <= 2 { None } else { Some((cur / 2).max(2)) }
}
/// 解析 Retry-After（只认秒数形式，HTTP 日期形式忽略走常规退避），封顶 60 秒
/// 与段重试封顶一致，防服务器给个天文数字把任务挂死。
fn retry_after_secs(headers: &ureq::http::HeaderMap) -> Option<u64> {
    headers.get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.min(60))
}
/// 可打断的重试等待：暂停/取消/降级单连接时立刻醒，不干等退避睡满。
fn retry_sleep_task(task: &HttpTask, attempt: u32, jitter_seed: u64) {
    let interval = app().settings.lock().unwrap().retry_interval_secs;
    let secs = retry_delay_secs(interval, attempt);
    let jitter = if secs > 0 { retry_jitter_ms(jitter_seed, attempt) } else { 0 };
    let deadline = Instant::now() + Duration::from_secs(secs) + Duration::from_millis(jitter);
    while Instant::now() < deadline {
        if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst)
            || task.range_downgrade_pending.load(Ordering::SeqCst)
            || task.file_changed_pending.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
fn sleep_interruptible(task: &HttpTask, dur: Duration) {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst)
            || task.range_downgrade_pending.load(Ordering::SeqCst)
            || task.file_changed_pending.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 只要还在真正下进数据，之前的重试红字就是过期提示，立刻清掉。
/// 断网自动重试计数不在这里清零（防反复断网无限重试），手动继续/完成才清。
fn note_progress(task: &HttpTask) {
    *task.last_progress.lock().unwrap() = Instant::now();
    // 已判失败的任务红字不许被其他连接的迟到进度清掉，失败原因要留给用户看
    if !task.failed.load(Ordering::SeqCst) {
        task.clear_error();
    }
}

struct ConnGuard<'a>(&'a HttpTask);
impl<'a> ConnGuard<'a> {
    fn new(task: &'a HttpTask) -> Self {
        task.active_connections.fetch_add(1, Ordering::SeqCst);
        ConnGuard(task)
    }
}
impl Drop for ConnGuard<'_> {
    fn drop(&mut self) {
        self.0.active_connections.fetch_sub(1, Ordering::SeqCst);
    }
}

fn download_segment(task: &Arc<HttpTask>, file: &std::fs::File, seg: &Segment, worker_index: usize) -> bool {
    let _conn = ConnGuard::new(task);
    let settings = current_settings();
    let max_retry = settings.retry_count;
    // 重试总上限：有进展只清连续失败计数，总失败数不清，防滴水式反复断连无限重试
    let max_total_failures = if max_retry == 0 { 0 } else { max_retry.saturating_mul(4).max(max_retry + 4) };
    let idle_timeout = Duration::from_secs(10); // v0.2.7 停滞判定 45s→10s：10 秒没数据判假死重试
    let candidates = settings.ua_candidates(host_of(&task.url).as_deref());
    let mut attempt: u32 = 0;        // 连续失败（决定退避间隔）
    let mut total_failures: u32 = 0; // 总失败（决定总上限）
    let mut ua_idx: usize = 0;
    let mut forbidden_retries: u32 = 0;   // 403 真拒绝已重试次数，上限 3
    let mut conn_limit_retries: u32 = 0;  // 403 限连接退避次数，不算失败
    let mut last_evict_check = Instant::now();
    let mut last_note_at: Option<Instant> = None; // 逐块记账节流（见写盘处）
    // 429/503 的 Retry-After：本轮失败按服务器给的间隔等，不按常规退避抢跑
    let mut retry_after: Option<u64> = None;
    macro_rules! fail_or_retry {
        ($msg:expr) => {{
            attempt += 1;
            total_failures += 1;
            ua_idx += 1;
            if attempt > max_retry || total_failures > max_total_failures {
                // 尾部抢占的重复段失败只放弃重复段，不拖垮整个任务
                if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                    task.failed.store(true, Ordering::SeqCst);
                    *task.error.lock().unwrap() = Some($msg);
                }
                return false;
            }
            *task.error.lock().unwrap() = Some(format!("{}，正在自动重试…", $msg));
            match retry_after.take() {
                Some(secs) => sleep_interruptible(task, Duration::from_secs(secs)),
                None => retry_sleep_task(task, attempt, seg.start ^ (worker_index as u64) << 32),
            }
            continue;
        }};
    }
    loop {
        if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst)
            || seg.cancelled.load(Ordering::SeqCst)
            || task.range_downgrade_pending.load(Ordering::SeqCst)
            || task.file_changed_pending.load(Ordering::SeqCst) {
            return true;
        }
        // 429/503/403限连接降并发后，超出上限的 worker 退出（段留给别人认领）
        let cc = task.conn_cap.load(Ordering::SeqCst);
        if cc > 0 && worker_index >= cc {
            return true;
        }
        let pos = seg.start + seg.done.load(Ordering::SeqCst);
        let end = seg.end.load(Ordering::SeqCst);
        if pos >= end {
            task.clear_error(); // 单段下满清红字
            return true;
        }
        // 单段未知终点（end=MAX）但已下到总大小：算完成，别再发请求空转
        let total_now = task.total.load(Ordering::SeqCst);
        if end == u64::MAX && total_now > 0 && pos >= total_now {
            seg.end.store(pos, Ordering::SeqCst);
            task.clear_error();
            return true;
        }
        let range_mode = task.range_mode.load(Ordering::SeqCst);
        let sequential = task.sequential_mode.load(Ordering::SeqCst);
        // 降级单连接后只发普通 GET 顺序下，绝不再发 Range（服务器不认，拼段会坏文件）
        let range_requested = !sequential && (range_mode || pos > 0);
        let (ua_key, ua) = &candidates[ua_idx.min(candidates.len() - 1)];
        // 续传校验：还是当初那一版才给这一段，换版就整份发（200）。
        // 无校验器维持现状靠总长校验，只记一次日志（弱 ETag 从不保存、不会发）。
        let validator = if range_requested { task.validator.lock().unwrap().clone() } else { None };
        let sent_if_range = validator.is_some();
        if range_requested && validator.is_none() && pos > 0 && !task.no_validator_logged.swap(true, Ordering::SeqCst) {
            eprintln!("[BlankDown] 任务 {} 本次续传无校验器（服务器没给强 ETag/Last-Modified），靠总长校验", task.id);
        }
        seg.reset_rate_window(); // 新连接单独测速，慢连接剔除只看这条连接
        // 连接被重置（VPN TUN 常见）时换 IP 族重试，不再原地反复撞同一地址
        let call_result = call_with_family_fallback(&task.url, |ag| {
            let mut req = ag.get(&task.url).header("User-Agent", ua.as_str()).header("Accept-Encoding", "identity");
            if range_requested {
                if end == u64::MAX {
                    req = req.header("Range", format!("bytes={pos}-"));
                } else {
                    req = req.header("Range", format!("bytes={}-{}", pos, end - 1));
                }
                if let Some(v) = &validator {
                    req = req.header("If-Range", v.value.as_str());
                }
            }
            for (k, v) in &task.headers {
                req = req.header(k.as_str(), v.as_str());
            }
            req.call()
        });
        let resp = match call_result {
            Ok(r) => r,
            Err(e) => {
                fail_or_retry!(friendly_http_error(&e));
            }
        };
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let content_length: Option<u64> = headers.get("content-length")
            .and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
        if status == 403 {
            // 区分限连接与真拒绝：其他连接最近 3 秒还在收数据 = 服务器限连接数。
            // 刚开下时成功连接可能还没收到首字节，先等几轮再判，防误判真拒绝把任务打死。
            let mut receiving_others = 0usize;
            for round in 0..4 {
                let (receiving, other_active) = {
                    let segs = task.segments.lock().unwrap();
                    let receiving = segs.iter()
                        .filter(|x| !std::ptr::eq(&***x, seg)
                            && x.active.load(Ordering::SeqCst) && x.remaining() > 0
                            && x.last_bytes_at.lock().unwrap().elapsed() < Duration::from_secs(3))
                        .count();
                    let other_active = segs.iter()
                        .filter(|x| !std::ptr::eq(&***x, seg)
                            && x.active.load(Ordering::SeqCst) && x.remaining() > 0)
                        .count();
                    (receiving, other_active)
                };
                receiving_others = receiving;
                if receiving > 0 || other_active == 0 || round == 3 {
                    break;
                }
                sleep_interruptible(task, Duration::from_millis(300));
            }
            if classify_403(receiving_others) {
                // 限连接：退避重试，并把域名并发上限记下来（与 429/503 同一套）
                let cap = receiving_others.max(1);
                let prev = task.conn_cap.load(Ordering::SeqCst);
                // 正在收数据的连接数是服务器上限的下界，瞬时少一根不代表上限降了；
                // 只在首次估计时定上限，之后不下调，免得把域名并发误记成 1 拖慢 24 小时。
                let new_cap = if prev == 0 { cap } else { prev };
                task.conn_cap.store(new_cap, Ordering::SeqCst);
                let allowed = task.allowed_workers.load(Ordering::SeqCst).max(1);
                task.allowed_workers.store(allowed.min(new_cap), Ordering::SeqCst);
                note_host_conn_cap(&task.url, new_cap);
                conn_limit_retries += 1;
                if conn_limit_retries > 60 {
                    // 长时间抢不到连接名额：把段还回池子避开一阵，别无限锤服务器
                    seg.avoid_worker.store(worker_index, Ordering::SeqCst);
                    *seg.avoid_until.lock().unwrap() = Some(Instant::now() + Duration::from_secs(5));
                    return true;
                }
                let backoff_ms = (500u64 << conn_limit_retries.min(3)).min(4000);
                sleep_interruptible(task, Duration::from_millis(backoff_ms));
                continue;
            }
            // 真拒绝（链接过期/需要登录）：换 UA 重试 3 次，仍 403 判真失败
            forbidden_retries += 1;
            ua_idx += 1;
            if forbidden_retries > max_retry.min(3) {
                if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                    task.failed.store(true, Ordering::SeqCst);
                }
                *task.error.lock().unwrap() = Some(
                    "服务器拒绝访问（403），重试 3 次仍失败，链接可能已过期或需要登录。可以先在浏览器里登录，再复制链接手动添加。".into());
                return false;
            }
            *task.error.lock().unwrap() = Some("服务器返回 403，正在自动重试…".into());
            retry_sleep_task(task, forbidden_retries, seg.start ^ (worker_index as u64) << 32);
            continue;
        }
        if status >= 400 {
            if status == 416 && task.total.load(Ordering::SeqCst) > 0 && pos >= task.total.load(Ordering::SeqCst) {
                task.clear_error();
                return true;
            }
            if status == 429 || status == 503 {
                // 限流/过载：并发立刻减半，并记住域名上限 24 小时
                let cur = task.allowed_workers.load(Ordering::SeqCst)
                    .max(task.active_connections.load(Ordering::SeqCst)).max(1);
                let halved = (cur / 2).max(1);
                task.allowed_workers.store(halved, Ordering::SeqCst);
                // 起步低并发撞 429 不落盘记上限（见 rate_limit_persist_cap），
                // 否则首请求被限流就把域名记成单连接 24 小时。
                if let Some(cap) = rate_limit_persist_cap(cur) {
                    let prev = task.conn_cap.load(Ordering::SeqCst);
                    task.conn_cap.store(if prev == 0 { cap } else { prev.min(cap) }, Ordering::SeqCst);
                    note_host_conn_cap(&task.url, cap);
                }
                // 服务器明说了等多久就等多久（封顶 60 秒），别按 1 秒退避抢跑再撞限流
                retry_after = retry_after_secs(&headers);
            }
            fail_or_retry!(format!("服务器返回 {status}，重试仍失败。链接可能过期，可复制链接手动重新添加"));
        }
        // Range 响应校验：206 严格校验起止/总长/体长，不符不写盘判失败重试；
        // 分段请求回 200 整文件 = 服务器不认 Range，降级单连接顺序下，绝不拼段。
        let mut skip_bytes: u64 = 0;
        if status == 206 {
            let cr = headers.get("content-range").and_then(|v| v.to_str().ok()).and_then(parse_content_range);
            // 第二道防线：服务器忽略 If-Range 照样回 206 新版尾巴时，
            // 响应强 ETag 与保存不一致就不写盘，停全部 worker 整份重下。
            let cr_total = cr.and_then(|(_, _, t)| t).unwrap_or(0);
            if !check_response_validator(task, &headers, cr_total) {
                return true;
            }
            match validate_range_response(pos, end, task.total.load(Ordering::SeqCst), cr, content_length) {
                Ok(total) => {
                    if task.total.load(Ordering::SeqCst) == 0 {
                        task.total.store(total, Ordering::SeqCst);
                    }
                }
                Err(why) => {
                    // 总长变了也是换版证据：整份重下，不再重试拼段
                    let known = task.total.load(Ordering::SeqCst);
                    if known > 0 && cr_total > 0 && cr_total != known {
                        signal_file_changed(task, validator_from_response(&headers), cr_total);
                        return true;
                    }
                    fail_or_retry!(format!("服务器返回的分段范围对不上（{why}），已拒绝写盘"));
                }
            }
        } else if status == 200 {
            if range_requested && sent_if_range {
                // 带 If-Range 回 200 = 文件变了（或服务器不认 Range）：
                // 旧字节全部作废整份从 0 下，绝不保留旧前缀拼接。
                signal_file_changed(task, validator_from_response(&headers),
                                    content_length.unwrap_or(0));
                return true;
            }
            // 200 写盘前同样过校验器（顺序续传跳前缀、首段保存校验器都在这里）
            if !check_response_validator(task, &headers, content_length.unwrap_or(0)) {
                return true;
            }
            if range_requested {
                let total = task.total.load(Ordering::SeqCst);
                if total > 0 && pos >= total {
                    task.clear_error();
                    return true;
                }
                // 没带 If-Range 回 200 = 服务器不认 Range：降级单连接保留连续前缀
                *task.notice.lock().unwrap() = Some(
                    "这个服务器不认分段请求（返回整文件），已自动降级为单连接顺序下载，不会下坏。".into());
                task.range_downgrade_pending.store(true, Ordering::SeqCst);
                return true;
            }
            if sequential {
                // 普通 GET 返回整文件：跳过已下的连续前缀，只写后面的部分
                let total = task.total.load(Ordering::SeqCst);
                if let Some(cl) = content_length {
                    if total > 0 && cl != total {
                        // 整文件大小变了 = 换版：整份重下不拼前缀
                        signal_file_changed(task, validator_from_response(&headers), cl);
                        return true;
                    }
                    if cl < pos {
                        signal_file_changed(task, validator_from_response(&headers), cl);
                        return true;
                    }
                }
                skip_bytes = pos;
            } else if end != u64::MAX {
                if let Some(cl) = content_length {
                    if cl < end - pos {
                        fail_or_retry!("服务器返回内容比本段还短，文件可能已变化".to_string());
                    }
                }
            }
        } else {
            fail_or_retry!(format!("服务器返回 {status}，不是预期的文件响应"));
        }
        if task.total.load(Ordering::SeqCst) == 0 && status == 200 && pos == 0 {
            if let Some(cl) = content_length {
                if cl > 0 {
                    task.total.store(cl, Ordering::SeqCst);
                }
            }
        }
        remember_ua_success(&task.url, ua_key);
        // 读 body 放到线程+通道，主线程带空闲超时收：长时间没数据判定假死并重试
        let mut reader = resp.into_body().into_reader();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, String>>(4);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(Ok(Vec::new()));
                        return;
                    }
                    Ok(n) => {
                        if tx.send(Ok(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        return;
                    }
                }
            }
        });
        let mut received: u64 = 0; // 本响应实际收到的字节（不含跳过部分）
        let mut skipped: u64 = 0;
        let mut clean_eof = false;
        let mut read_error: Option<String> = None;
        let mut last_data = Instant::now();
        loop {
            if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst)
                || seg.cancelled.load(Ordering::SeqCst)
                || task.range_downgrade_pending.load(Ordering::SeqCst)
                || task.file_changed_pending.load(Ordering::SeqCst) {
                return true;
            }
            let cur_pos = seg.start + seg.done.load(Ordering::SeqCst);
            let cur_end = seg.end.load(Ordering::SeqCst);
            if cur_pos >= cur_end {
                task.clear_error();
                return true;
            }
            // 慢连接剔除：每秒检查一次本连接近 10 秒均速 vs 全体中位数
            if last_evict_check.elapsed() >= Duration::from_secs(1)
                && range_mode && !sequential
                && !seg.duplicate_tail.load(Ordering::SeqCst) {
                last_evict_check = Instant::now();
                let (rate, span) = seg.window_rate();
                let rates: Vec<u64> = task.segments.lock().unwrap().iter()
                    .filter(|x| x.active.load(Ordering::SeqCst) && x.remaining() > 0
                        && !x.duplicate_tail.load(Ordering::SeqCst))
                    .filter_map(|x| {
                        let (r, sp) = x.window_rate();
                        (r > 0 && sp >= 2.0).then_some(r)
                    })
                    .collect();
                if rates.len() >= 2 {
                    let median = median_u64(rates);
                    if should_evict(rate, median, seg.remaining(), span,
                                    seg.evict_count.load(Ordering::SeqCst)) {
                        seg.evict_count.fetch_add(1, Ordering::SeqCst);
                        task.slow_evictions.fetch_add(1, Ordering::SeqCst);
                        seg.avoid_worker.store(worker_index, Ordering::SeqCst);
                        *seg.avoid_until.lock().unwrap() =
                            Some(Instant::now() + Duration::from_secs(2));
                        *task.notice.lock().unwrap() = Some(
                            "已剔除一条明显拖慢的连接，分段已交给其他连接继续。".into());
                        return true; // 断开还段，空闲连接优先接手
                    }
                }
            }
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Ok(chunk)) if chunk.is_empty() => {
                    clean_eof = true;
                    break;
                }
                Ok(Ok(chunk)) => {
                    last_data = Instant::now();
                    let mut data: &[u8] = &chunk;
                    if skipped < skip_bytes {
                        let skip_now = ((skip_bytes - skipped) as usize).min(data.len());
                        skipped += skip_now as u64;
                        data = &data[skip_now..];
                        if data.is_empty() {
                            continue;
                        }
                    }
                    let cur_pos = seg.start + seg.done.load(Ordering::SeqCst);
                    let cur_end = seg.end.load(Ordering::SeqCst);
                    if cur_pos >= cur_end {
                        task.clear_error();
                        return true;
                    }
                    let want = ((cur_end - cur_pos) as usize).min(data.len());
                    if write_at(file, &data[..want], cur_pos).is_err() {
                        task.failed.store(true, Ordering::SeqCst);
                        *task.error.lock().unwrap() = Some("写文件失败，磁盘可能满了。".into());
                        return false;
                    }
                    // 记账封顶：段终点被拆分/尾部结算收缩后，超出新终点的字节
                    // 不重复计数（那部分由新段/重复段负责）；重复段字节结算时才记。
                    {
                        let _guard = task.accounting.lock().unwrap();
                        let cap = seg.end.load(Ordering::SeqCst).saturating_sub(seg.start);
                        let done_now = seg.done.load(Ordering::SeqCst);
                        let new_done = done_now.saturating_add(want as u64).min(cap);
                        let counted = new_done.saturating_sub(done_now);
                        seg.done.store(new_done, Ordering::SeqCst);
                        if !seg.duplicate_tail.load(Ordering::SeqCst)
                            || seg.tail_settled.load(Ordering::SeqCst) {
                            task.downloaded.fetch_add(counted, Ordering::SeqCst);
                        }
                    }
                    // 测速采样/进度红字节流到 100ms：旧版每块（TLS 小包时
                    // 一秒几千块）都锁四把互斥锁算窗口速率，纯抢 CPU。
                    // 救援/剔除判据看 4–10 秒窗口、403 判据看 3 秒，
                    // 100ms 粒度绰绰有余；记账锁（防重叠段重复计数）不节流。
                    if last_note_at.map(|t| t.elapsed() >= Duration::from_millis(100)).unwrap_or(true) {
                        last_note_at = Some(Instant::now());
                        seg.note_bytes();
                        note_progress(task); // 收到数据清红字
                    }
                    received += want as u64;
                    attempt = 0; // 有进展清连续失败，总失败不清
                    forbidden_retries = 0;
                    rate_limit_task(task, want as u64);
                    if seg.remaining() == 0 {
                        task.clear_error();
                        return true;
                    }
                }
                Ok(Err(e)) => {
                    read_error = Some(e);
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if last_data.elapsed() > idle_timeout {
                        read_error = Some(format!("{} 秒没收到数据，连接可能假死了", idle_timeout.as_secs()));
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    read_error = Some("连接被关闭".into());
                    break;
                }
            }
        }
        if seg.remaining() == 0 {
            task.clear_error();
            return true;
        }
        // 干净收尾且已下满总大小（单段服务器常见）：直接完成
        if clean_eof && read_error.is_none() {
            let total_now = task.total.load(Ordering::SeqCst);
            let pos_now = seg.start + seg.done.load(Ordering::SeqCst);
            if total_now > 0 && pos_now >= total_now && seg.end.load(Ordering::SeqCst) == u64::MAX {
                seg.end.store(pos_now, Ordering::SeqCst);
                task.clear_error();
                return true;
            }
        }
        // 未知总大小的单段：只有干净收尾且字节数对得上 Content-Length 才算下完
        if !range_mode && task.total.load(Ordering::SeqCst) == 0 {
            let length_ok = content_length.map(|cl| skipped + received >= cl || cl == 0).unwrap_or(true);
            if clean_eof && read_error.is_none() && length_ok {
                let downloaded = task.downloaded.load(Ordering::SeqCst);
                task.total.store(downloaded, Ordering::SeqCst);
                seg.end.store(seg.start + seg.done.load(Ordering::SeqCst), Ordering::SeqCst);
                task.clear_error();
                return true;
            }
        }
        let reason = if let Some(e) = read_error {
            format!("连接中断（{e}）")
        } else if content_length.map(|cl| skipped + received < cl).unwrap_or(false) {
            "连接提前结束，收到的数据比服务器声明的少".to_string()
        } else {
            "连接提前结束，本段还没下完".to_string()
        };
        fail_or_retry!(format!("{reason}，已自动重试多次。点继续可以断点续传"));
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
/// hash_check 开或给了预期哈希时下完自动算（后台线程）；算完对照预期，详情下发 hash_ok。
fn maybe_hash_check(task: &Arc<HttpTask>, path: &Path) {
    if !current_settings().hash_check && task.expected_sha256.lock().unwrap().is_none() {
        return;
    }
    compute_hash_async(task.clone(), path.to_path_buf());
}
fn compute_hash_async(task: Arc<HttpTask>, path: PathBuf) {
    std::thread::spawn(move || {
        if let Ok(hex) = sha256_file(&path) {
            let expected = task.expected_sha256.lock().unwrap().clone();
            if let Some(exp) = expected {
                if exp != hex {
                    *task.notice.lock().unwrap() = Some(
                        "SHA-256 与预期不一致，文件可能下坏或链接内容变了，建议重新下载。".into());
                }
            }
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
    let id = alloc_task_id();
    let scheduled = opts.is_scheduled();
    let (state, error) = if !current_settings().bt_enabled {
        (TaskState::Error, Some("种子/磁力功能已在设置里关闭，去「种子与磁力」打开后再添加。".into()))
    } else if scheduled {
        (TaskState::Scheduled, None)
    } else {
        (TaskState::Probing, None)
    };
    let task = Arc::new(TorrentTask {
        id,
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
        speed_limit_kbps: AtomicU64::new(clamp_speed_limit_kbps(opts.speed_limit_kbps)),
        scheduled_at: AtomicU64::new(if scheduled { opts.scheduled_at } else { 0 }),
        auto_retry_count: AtomicU32::new(0),
        next_retry_at: AtomicU64::new(0),
        path: Mutex::new(None),
        category: Mutex::new(current_settings().match_category(
            &magnet_name(&url).unwrap_or_default()).name),
    });
    app.tasks.lock().unwrap().push(Arc::new(TaskEntry { id, kind: TaskKind::Torrent(task.clone()) }));
    save_tasks();
    if state == TaskState::Probing {
        start_torrent(task);
    }
    id
}

/// 种子监听端口候选段：首选 16881..16891（段内占用自动顺延下一端口，
/// librqbit create_tcp_listener 逐个试），整段被占再换下一段，最后随机高位段。
/// 不开 UPnP：手机移动网络不在自家路由器后，端口映射无意义（功课第 4 节）。
fn bt_listen_port_ranges() -> Vec<std::ops::Range<u16>> {
    let seed = (now_unix() ^ (std::process::id() as u64).wrapping_mul(2654435761)) % 20000;
    let random_base = 40000 + seed as u16;
    vec![
        16881..16891,
        26881..26891,
        36881..36891,
        random_base..random_base.saturating_add(10),
    ]
}

fn start_torrent(task: Arc<TorrentTask>) {
    let app = app();
    // 种子吃同时任务数：名额满了排队（已下完重新入引擎做种不占名额）
    let already_done = task.cached_total.load(Ordering::SeqCst) > 0
        && task.cached_downloaded.load(Ordering::SeqCst) >= task.cached_total.load(Ordering::SeqCst);
    if !already_done
        && active_download_count_excluding(task.id) >= current_settings().max_concurrent {
        task.clock.stop();
        *task.state.lock().unwrap() = TaskState::Queued;
        save_tasks();
        return;
    }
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
                    // 建会话串行化：并发加种子只建一个会话，监听端口不打架
                    let _init_guard = app.torrent_session_init.lock().await;
                    let existing2 = app.torrent_session.lock().unwrap().clone();
                    if let Some(s) = existing2 {
                        s
                    } else {
                    let dir = PathBuf::from(&settings.download_dir);
                    let _ = std::fs::create_dir_all(&dir);
                    // DHT/额外 Tracker/限速在建会话时定；限速之后可运行时改，
                    // DHT 与 Tracker 改了要重启应用（新会话）才生效，界面上会写明。
                    // listen_port_range 必须设：不设引擎不开 TCP 监听、announce 端口为 0，
                    // 别人连不进来，做种是假的（v0.2.9 本地闭环实测根因）。
                    let trackers: std::collections::HashSet<url::Url> = settings.bt_trackers
                        .lines().map(|l| l.trim()).filter(|l| !l.is_empty())
                        .filter_map(|l| url::Url::parse(l).ok()).collect();
                    let mut created: Option<Arc<librqbit::Session>> = None;
                    let mut last_err = String::new();
                    for range in bt_listen_port_ranges() {
                        let opts = librqbit::SessionOptions {
                            disable_dht: !settings.bt_dht,
                            trackers: trackers.clone(),
                            listen_port_range: Some(range),
                            enable_upnp_port_forwarding: false,
                            ratelimits: librqbit::limits::LimitsConfig {
                                upload_bps: kbps_to_bps(settings.bt_upload_limit_kbps),
                                download_bps: kbps_to_bps(settings.speed_limit_kbps),
                            },
                            ..Default::default()
                        };
                        match librqbit::Session::new_with_opts(dir.clone(), opts).await {
                            Ok(s) => { created = Some(s); break; }
                            Err(e) => {
                                last_err = format!("{e:#}");
                                // 只有端口占用才换段重试，其他失败重试也没用
                                if !last_err.contains("listening") && !last_err.contains("no free TCP") {
                                    break;
                                }
                            }
                        }
                    }
                    match created {
                        Some(s) => {
                            app.bt_listen_port.store(
                                s.tcp_listen_port().unwrap_or(0) as u64, Ordering::SeqCst);
                            *app.torrent_session.lock().unwrap() = Some(s.clone());
                            s
                        }
                        None => {
                            task.clock.stop();
                            *task.error.lock().unwrap() = Some(format!("种子引擎启动失败：{last_err}"));
                            *task.state.lock().unwrap() = TaskState::Error;
                            return;
                        }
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
        if let Some(d) = explicit.as_deref().map(|d| d.trim()).filter(|d| !d.is_empty()) {
            remember_last_save_dir(Path::new(d)); // 只记用户明确选的目录
        }
        let output_base = output_folder.clone().unwrap_or_else(|| settings.download_dir.clone());
        // overwrite 必须 true：librqbit 靠它允许在已有文件上校验续下，
        // file_exists 的 rename/skip 对种子不适用（引擎自己校验已有分片），不做假生效。
        // 单任务限速经 ratelimits 入引擎生效（librqbit 运行时无改单种子限速的接口，
        // 改限速走 set_task_speed_limit 的暂停→移出引擎→重新入引擎自动完成）；
        // 全局限速在会话层同时生效，运行时改走 session.ratelimits 原子替换。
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
                        *task.name.lock().unwrap() = n.clone();
                        *task.path.lock().unwrap() = Some(
                            Path::new(&output_base).join(sanitize_filename(&n)).to_string_lossy().into_owned());
                        *task.category.lock().unwrap() = current_settings().match_category(&n).name;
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
    // 非零下限钳 16KiB/s：令牌桶小于单块请求时 librqbit 会拒请求断连接
    let kbps = clamp_speed_limit_kbps(kbps);
    if kbps == 0 { None } else { std::num::NonZeroU32::new((kbps.saturating_mul(1024)).min(u32::MAX as u64) as u32) }
}
/// 全局/上传限速运行时改：直链走原子共享值，种子走会话限速器原子替换，立刻生效。
fn apply_runtime_limits() {
    let cs = current_settings();
    sync_global_speed_limit(cs.speed_limit_kbps);
    if let Some(session) = app().torrent_session.lock().unwrap().clone() {
        session.ratelimits.set_upload_bps(kbps_to_bps(cs.bt_upload_limit_kbps));
        session.ratelimits.set_download_bps(kbps_to_bps(cs.speed_limit_kbps));
    }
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
            continue;
        }
        // 刚下完：结算用时、记完成时刻
        if *t.state.lock().unwrap() == TaskState::Downloading {
            t.clock.stop();
            if t.finished_at.load(Ordering::SeqCst) == 0 {
                t.finished_at.store(now_unix(), Ordering::SeqCst);
            }
            *t.error.lock().unwrap() = None; // 完成清红字
            *t.state.lock().unwrap() = TaskState::Done;
            save_tasks();
            promote_queued(); // 做种不占下载名额，排队的接上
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

/// 全局限速直链+种子合计：直链走全局限速器，种子会话限速 = 全局 - 直链当前速度
/// （最低 16KiB/s，低于单块请求令牌桶会拒请求断连接，宁可合计略超也不断种子）。
fn global_limit_tick() {
    let settings = current_settings();
    let Some(session) = app().torrent_session.lock().unwrap().clone() else { return };
    if settings.speed_limit_kbps == 0 {
        session.ratelimits.set_download_bps(None);
        return;
    }
    static SAMPLE: OnceLock<Mutex<(Instant, u64)>> = OnceLock::new();
    let sample = SAMPLE.get_or_init(|| Mutex::new((Instant::now(), 0)));
    let http_downloaded: u64 = app().tasks.lock().unwrap().iter().map(|e| match &e.kind {
        TaskKind::Http(t) => t.downloaded.load(Ordering::SeqCst),
        _ => 0,
    }).sum();
    let http_bps = {
        let mut g = sample.lock().unwrap();
        let dt = g.0.elapsed().as_secs_f64();
        let bps = if dt >= 0.5 {
            (http_downloaded.saturating_sub(g.1) as f64 / dt) as u64
        } else {
            0
        };
        if dt >= 0.5 {
            *g = (Instant::now(), http_downloaded);
        }
        bps
    };
    let global_bps = settings.speed_limit_kbps.saturating_mul(1024);
    let torrent_bps = global_bps.saturating_sub(http_bps).max(16 * 1024);
    session.ratelimits.set_download_bps(std::num::NonZeroU32::new(torrent_bps.min(u32::MAX as u64) as u32));
}

/// 停掉种子引擎里的任务（清理已完成/自动清理时用，文件保留）。
fn stop_torrent_engine(t: &TorrentTask) {
    let app = app();
    let session_opt = app.torrent_session.lock().unwrap().clone();
                        let handle_opt = t.handle.lock().unwrap().clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
        let tid = handle.id();
        app.runtime.spawn(async move {
            let _ = session.delete(tid.into(), false).await;
        });
    }
    *t.handle.lock().unwrap() = None;
    t.seed_stopped.store(true, Ordering::SeqCst);
}

/// 已完成记录自动清理：超过保留天数的 done 记录删掉（文件保留）。
fn auto_clean_done() {
    let days = current_settings().auto_clean_done_days;
    if days == 0 {
        return;
    }
    let cutoff = now_unix().saturating_sub(days * 86400);
    let app = app();
    let expired: Vec<Arc<TorrentTask>> = app.tasks.lock().unwrap().iter().filter_map(|e| match &e.kind {
        TaskKind::Torrent(t) if *t.state.lock().unwrap() == TaskState::Done
            && t.finished_at.load(Ordering::SeqCst) > 0
            && t.finished_at.load(Ordering::SeqCst) < cutoff => Some(t.clone()),
        _ => None,
    }).collect();
    for t in &expired {
        stop_torrent_engine(t); // 清理记录前先停做种
    }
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

const MAX_TORRENT_BYTES: u64 = 16 * 1024 * 1024; // 远程 .torrent 大小上限 16MB
fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    let ag = agent_for_url(url);
    let settings = current_settings();
    let candidates = settings.ua_candidates(host_of(url).as_deref());
    let mut last_err = String::new();
    for (key, ua) in &candidates {
        match fetch_bytes_once(&ag, url, ua) {
            Ok(bytes) => {
                remember_ua_success(url, key);
                validate_bencode(&bytes)?;
                return Ok(bytes);
            }
            Err(e) => {
                let ua_blocked = ["401", "403", "405", "406", "429"].iter().any(|c| e.contains(c));
                last_err = e;
                if !ua_blocked {
                    break;
                }
            }
        }
    }
    Err(last_err)
}
fn fetch_bytes_once(_ag: &ureq::Agent, url: &str, ua: &str) -> Result<Vec<u8>, String> {
    let resp = call_with_family_fallback(url, |ag| ag.get(url).header("User-Agent", ua).call())
        .map_err(|e| friendly_http_error(&e))?;
    if resp.status().as_u16() >= 400 {
        return Err(format!("服务器返回 {}，种子文件下载失败。", resp.status().as_u16()));
    }
    if let Some(cl) = resp.headers().get("content-length")
        .and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()) {
        if cl > MAX_TORRENT_BYTES {
            return Err(format!("种子文件太大（{}MB），超过 16MB 上限，不像正常 .torrent。", cl / 1024 / 1024));
        }
    }
    let mut reader = resp.into_body().into_reader();
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        if out.len() as u64 + n as u64 > MAX_TORRENT_BYTES {
            return Err("种子文件超过 16MB 上限，不像正常 .torrent。".into());
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}
/// bencode 结构校验：深度上限 64、防深嵌套打爆解析器；必须是单个完整字典。
fn validate_bencode(data: &[u8]) -> Result<(), String> {
    fn parse(data: &[u8], pos: &mut usize, depth: usize) -> Result<(), String> {
        if depth > 64 {
            return Err("种子文件嵌套太深，格式可疑。".into());
        }
        let Some(&b) = data.get(*pos) else { return Err("种子文件不完整。".into()) };
        match b {
            b'i' => {
                let end = data[*pos..].iter().position(|&c| c == b'e')
                    .ok_or("种子文件格式不对（整数没结尾）。")? + *pos;
                let num = std::str::from_utf8(&data[*pos + 1..end]).map_err(|_| "种子文件格式不对。")?;
                num.parse::<i64>().map_err(|_| "种子文件格式不对（整数）。")?;
                *pos = end + 1;
                Ok(())
            }
            b'l' | b'd' => {
                *pos += 1;
                loop {
                    match data.get(*pos) {
                        Some(b'e') => {
                            *pos += 1;
                            return Ok(());
                        }
                        Some(_) => parse(data, pos, depth + 1)?,
                        None => return Err("种子文件不完整。".into()),
                    }
                }
            }
            b'0'..=b'9' => {
                let colon = data[*pos..].iter().position(|&c| c == b':')
                    .ok_or("种子文件格式不对（字符串）。")? + *pos;
                let len: usize = std::str::from_utf8(&data[*pos..colon])
                    .map_err(|_| "种子文件格式不对。")?
                    .parse().map_err(|_| "种子文件格式不对（字符串长度）。")?;
                let start = colon + 1;
                if start.checked_add(len).map(|e| e > data.len()).unwrap_or(true) {
                    return Err("种子文件不完整（字符串越界）。".into());
                }
                *pos = start + len;
                Ok(())
            }
            _ => Err("种子文件格式不对（不是 bencode）。".into()),
        }
    }
    if data.first() != Some(&b'd') {
        return Err("这不是有效的 .torrent 文件（顶层不是字典）。".into());
    }
    let mut pos = 0;
    parse(data, &mut pos, 0)?;
    if pos != data.len() {
        return Err("种子文件后面有多余数据，格式可疑。".into());
    }
    Ok(())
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
    let lower = url.to_lowercase();
    lower.starts_with("magnet:")
        || lower.split(['?', '#']).next().map(|p| p.ends_with(".torrent")).unwrap_or(false)
}
/// 严格校验下载链接：协议大小写不敏感，磁力认 v1 btih 和 v2 btmh。
pub fn valid_download_link(text: &str) -> bool {
    let t = text.trim();
    if t.len() < 10 || t.len() > 4096 || t.contains(char::is_whitespace) || t.eq_ignore_ascii_case("null") {
        return false;
    }
    let lower = t.to_lowercase();
    if let Some(rest) = lower.strip_prefix("magnet:?") {
        return rest.split('&').any(|kv| {
            kv.strip_prefix("xt=urn:btih:")
                .map(|h| h.len() >= 32 && h.chars().all(|c| c.is_ascii_alphanumeric()))
                .unwrap_or(false)
                || kv.strip_prefix("xt=urn:btmh:")
                    .map(|h| h.len() >= 32 && h.chars().all(|c| c.is_ascii_alphanumeric()))
                    .unwrap_or(false)
        });
    }
    let rest = match lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) {
        Some(r) => r,
        None => return false,
    };
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = hostport.rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("");
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    if host == "localhost" {
        return true;
    }
    // IPv6 字面量 [::1] 形式
    if hostport.starts_with('[') && hostport.contains(']') {
        return true;
    }
    if !host.contains('.') || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return false;
    }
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
        remember_dismissed(link);
        return;
    }
    let _ = add_link(link, Vec::new(), AddOptions::default());
    remember_dismissed(link);
    *app.clipboard_pending.lock().unwrap() = None;
}

pub fn report_clipboard(text: &str) {
    let app = app();
    if !app.settings.lock().unwrap().clipboard_watch {
        return;
    }
    // 带标题的分享文本（“文件名 https://…”）先把链接抠出来
    let raw = text.trim().to_string();
    let t = parse_import_links(&raw).into_iter().next().unwrap_or(raw);
    let lower = t.to_lowercase();
    let looks_attempt = lower.starts_with("http://") || lower.starts_with("https://")
        || lower.starts_with("magnet:") || t.contains("://");
    if !looks_attempt {
        return;
    }
    let gen = app.clipboard_gen.fetch_add(1, Ordering::SeqCst) + 1;
    *app.clipboard_pending.lock().unwrap() = None;
    *app.clipboard_notice.lock().unwrap() = None;
    if app.clipboard_dismissed.lock().unwrap().contains(&t) {
        *app.clipboard_seen.lock().unwrap() = t;
        return;
    }
    // 复制自己任务的链接不反弹提示
    let own = app.tasks.lock().unwrap().iter().any(|e| match &e.kind {
        TaskKind::Http(x) => x.url == t,
        TaskKind::Torrent(x) => x.url == t,
    });
    if own {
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
        let reason = if lower.starts_with("magnet:") {
            "剪贴板里的磁力链接格式不对：缺少有效的 info-hash（xt=urn:btih:…），下不了。复制完整的磁力链接再试。"
        } else if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            "剪贴板里的链接协议不支持：只支持 http/https 直链和磁力链接。"
        } else {
            "剪贴板里的链接格式不对：主机名不像有效域名/IP，可能复制时少了一截。下不了，重新复制完整链接再试。"
        };
        *app.clipboard_notice.lock().unwrap() = Some(reason.to_string());
        return;
    }
    if !current_settings().clipboard_link_allowed(&t) {
        return;
    }
    if lower.starts_with("magnet:?") {
        if current_settings().silent_download {
            silent_add_clipboard(&t);
        } else {
            *app.clipboard_pending.lock().unwrap() = Some(t);
        }
        return;
    }
    // v0.2.9 先提示后探测：复制完立刻弹，HEAD 探测后台跑，
    // 探出是网页/下不了再撤下提示并说明原因，不让用户干等网络。
    if !current_settings().silent_download {
        *app.clipboard_pending.lock().unwrap() = Some(t.clone());
    }
    std::thread::spawn(move || {
        let result = probe_head_only(&t, &[]);
        let app = crate::app();
        if app.clipboard_gen.load(Ordering::SeqCst) != gen {
            return;
        }
        match result {
            Ok(p) if p.content_type.contains("text/html") => {
                *app.clipboard_pending.lock().unwrap() = None;
                *app.clipboard_notice.lock().unwrap() = Some(
                    "剪贴板里的链接打开是网页、不是文件，下不了。需要文件直链，或在浏览器里找到真正的下载链接再复制。".into(),
                );
            }
            Ok(_) => {
                if current_settings().silent_download {
                    silent_add_clipboard(&t);
                } else {
                    *app.clipboard_pending.lock().unwrap() = Some(t);
                }
            }
            Err(e) if e.contains("405") || e.contains("501") => {
                // 服务器不支持 HEAD 探测，不消耗链接直接提示用户决定
                if current_settings().silent_download {
                    silent_add_clipboard(&t);
                } else {
                    *app.clipboard_pending.lock().unwrap() = Some(t);
                }
            }
            Err(e) => {
                *app.clipboard_pending.lock().unwrap() = None;
                *app.clipboard_notice.lock().unwrap() = Some(format!("剪贴板里的链接下不了：{e}"));
            }
        }
    });
}

// ---------- 批量导入 / 备份 ----------
/// 解析多行链接列表：每行一条，容忍行首序号/符号和链接前后夹文字，
/// 空行和 # 注释行跳过；只提取 http/https/magnet 链接本身。
fn parse_import_links(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let lower = line.to_lowercase();
        let mut starts: Vec<usize> = Vec::new();
        for pat in ["https://", "http://", "magnet:?"] {
            let mut from = 0;
            while let Some(pos) = lower[from..].find(pat) {
                starts.push(from + pos);
                from += pos + pat.len();
            }
        }
        starts.sort_unstable();
        for start in starts {
            let rest = &line[start..];
            let end = rest.find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '<' || c == '>' || c == '|' )
                .unwrap_or(rest.len());
            let link = rest[..end].trim_end_matches(['。', '，', ',', ';', '；', '.', '!', '?', '）', ')', ']', '}', '、']);
            if !link.is_empty() && !out.iter().any(|x| x == link) {
                out.push(link.to_string());
            }
        }
    }
    out
}

/// 备份文件格式：{app, version, exported_at, settings, tasks}。
fn make_backup(settings: &Settings, tasks: &[SavedTask]) -> serde_json::Value {
    // 备份脱敏：代理密码、任务请求头（Cookie 等）不进备份文件
    let mut settings = settings.clone();
    if let Some(at) = settings.proxy_url.rfind('@') {
        if let Some(scheme_end) = settings.proxy_url.find("://") {
            settings.proxy_url = format!("{}***{}", &settings.proxy_url[..scheme_end + 3], &settings.proxy_url[at..]);
        }
    }
    let tasks: Vec<SavedTask> = tasks.iter().map(|t| {
        let mut t = t.clone();
        t.headers = Vec::new();
        t
    }).collect();
    serde_json::json!({
        "app": "BlankDown",
        "version": 1,
        "exported_at": now_unix(),
        "settings": serde_json::to_value(&settings).unwrap_or(serde_json::json!({})),
        "tasks": serde_json::to_value(&tasks).unwrap_or(serde_json::json!([])),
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
        if s.proxy_url.contains("***") {
            s.proxy_url = current.proxy_url.clone(); // 备份里代理密码已脱敏，保留本机现值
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
                    let session_opt = app.torrent_session.lock().unwrap().clone();
                        let handle_opt = t.handle.lock().unwrap().clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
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
        let id = alloc_task_id();
        // 状态/进度/目录/限速/定时/预期哈希全保留；下载中的恢复为暂停，不立刻全部重下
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
                t.clock.stop();
                t.resume_pending.store(false, Ordering::SeqCst);
                t.paused.store(true, Ordering::SeqCst);
                *t.state.lock().unwrap() = TaskState::Paused;
            }
            TaskKind::Torrent(t) => {
                let state = *t.state.lock().unwrap();
                if state == TaskState::Done {
                    // 已完成但在做种：暂停=停做种，状态保持已完成
                    if !t.seed_stopped.load(Ordering::SeqCst) {
                        t.seed_stopped.store(true, Ordering::SeqCst);
                        let app = app();
                        let session_opt = app.torrent_session.lock().unwrap().clone();
                        let handle_opt = t.handle.lock().unwrap().clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
                            app.runtime.spawn(async move {
                                let _ = session.pause(&handle).await;
                            });
                        }
                    }
                    return;
                }
                t.clock.stop();
                let app = app();
                let session_opt = app.torrent_session.lock().unwrap().clone();
                        let handle_opt = t.handle.lock().unwrap().clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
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
                if state == TaskState::Done {
                    return;
                }
                if matches!(state, TaskState::Downloading | TaskState::Probing)
                    && !t.paused.load(Ordering::SeqCst) {
                    return;
                }
                if t.paused.load(Ordering::SeqCst) && t.running.load(Ordering::SeqCst) {
                    // 暂停收尾中点继续：记下待继续并解暂停，调度循环或收尾后重跑
                    t.resume_pending.store(true, Ordering::SeqCst);
                    t.paused.store(false, Ordering::SeqCst);
                    *t.state.lock().unwrap() = TaskState::Downloading;
                    t.clock.start();
                    if manual {
                        t.scheduled_at.store(0, Ordering::SeqCst);
                        t.auto_retry_count.store(0, Ordering::SeqCst);
                        t.next_retry_at.store(0, Ordering::SeqCst);
                        if state == TaskState::Error {
                            t.validator_restarts.store(0, Ordering::SeqCst); // 报错后用户点继续：换版重下额度恢复（暂停再继续不清）
                        }
                    }
                    return;
                }
                if manual {
                    t.scheduled_at.store(0, Ordering::SeqCst);
                    t.auto_retry_count.store(0, Ordering::SeqCst);
                    t.next_retry_at.store(0, Ordering::SeqCst);
                    if state == TaskState::Error {
                        t.validator_restarts.store(0, Ordering::SeqCst); // 报错后用户点继续：换版重下额度恢复（暂停再继续不清）
                    }
                }
                spawn_http(t.clone());
            }
            TaskKind::Torrent(t) => {
                let state = *t.state.lock().unwrap();
                if matches!(state, TaskState::Downloading | TaskState::Probing) {
                    return;
                }
                if state == TaskState::Done {
                    // 恢复做种：有 handle 直接 unpause；重启后没 handle 重新入引擎校验后做种
                    if t.handle.lock().unwrap().is_none() {
                        t.seed_stopped.store(false, Ordering::SeqCst);
                        start_torrent(t.clone());
                    } else if t.seed_stopped.load(Ordering::SeqCst) {
                        t.seed_stopped.store(false, Ordering::SeqCst);
                        let app = app();
                        let session_opt = app.torrent_session.lock().unwrap().clone();
                        let handle_opt = t.handle.lock().unwrap().clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
                            app.runtime.spawn(async move {
                                let _ = session.unpause(&handle).await;
                            });
                        }
                    }
                    save_tasks();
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
                    let session_opt = app.torrent_session.lock().unwrap().clone();
                        let handle_opt = t.handle.lock().unwrap().clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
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
        let active = match &e.kind {
            TaskKind::Http(t) => matches!(*t.state.lock().unwrap(),
                TaskState::Downloading | TaskState::Probing | TaskState::Queued | TaskState::Scheduled),
            TaskKind::Torrent(t) => matches!(*t.state.lock().unwrap(),
                TaskState::Downloading | TaskState::Probing | TaskState::Queued | TaskState::Scheduled)
                || (*t.state.lock().unwrap() == TaskState::Done && !t.seed_stopped.load(Ordering::SeqCst)
                    && t.handle.lock().unwrap().is_some()),
        };
        active.then_some(e.id)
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
            // 先把定时写好落盘，再停引擎；停失败任务也还是定时状态，不会丢
            t.scheduled_at.store(at, Ordering::SeqCst);
            t.clock.stop();
            *t.state.lock().unwrap() = TaskState::Scheduled;
            save_tasks();
            let app = app();
            let session_opt = app.torrent_session.lock().unwrap().clone();
                        let handle_opt = t.handle.lock().unwrap().clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
                app.runtime.spawn(async move {
                    let _ = session.pause(&handle).await;
                });
            }
        }
    }
    save_tasks();
    promote_queued();
    true
}
/// 单任务限速（接口：POST /api/task/{id}/speed-limit，body {"speed_limit_kbps": N}，
/// N=0 不限，非零下限钳 16KiB/s）。
/// 直链：原子值立刻生效，不用暂停。种子：librqbit 无运行时改单种子限速接口，
/// 自动暂停→移出引擎（不删文件）→按新限速重新入引擎恢复，断点靠校验续上，
/// 只是连接短暂重建；已暂停/已停做种的任务只移出引擎，等用户继续时按新限速入引擎。
fn set_task_speed_limit(id: u64, kbps: u64) -> bool {
    let kbps = clamp_speed_limit_kbps(kbps);
    let Some(entry) = find_task(id) else { return false };
    match &entry.kind {
        TaskKind::Http(t) => {
            if t.speed_limit_kbps.swap(kbps, Ordering::SeqCst) != kbps {
                t.limiter.reset();
            }
        }
        TaskKind::Torrent(t) => {
            let old = t.speed_limit_kbps.swap(kbps, Ordering::SeqCst);
            if old != kbps {
                let state = *t.state.lock().unwrap();
                let was_active = matches!(state, TaskState::Downloading | TaskState::Probing)
                    || (state == TaskState::Done && !t.seed_stopped.load(Ordering::SeqCst));
                let handle = t.handle.lock().unwrap().clone();
                let session = app().torrent_session.lock().unwrap().clone();
                if let (Some(handle), Some(session)) = (handle, session) {
                    let stats = handle.stats();
                    t.cached_downloaded.store(stats.progress_bytes, Ordering::SeqCst);
                    t.cached_total.store(stats.total_bytes, Ordering::SeqCst);
                    let task = t.clone();
                    app().runtime.spawn(async move {
                        let tid = handle.id();
                        let _ = session.delete(tid.into(), false).await;
                        *task.handle.lock().unwrap() = None;
                        // 移出引擎期间用户暂停/删除了任务，就不要擅自恢复
                        let state_now = *task.state.lock().unwrap();
                        if was_active && find_task(task.id).is_some()
                            && !matches!(state_now, TaskState::Paused | TaskState::Scheduled) {
                            start_torrent(task); // 按新限速重新入引擎自动恢复
                        }
                    });
                }
            }
        }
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
                        let _ = std::fs::remove_file(t.part_file(&path));
                        let _ = std::fs::remove_file(t.sidecar_file(&path));
                    } else if delete_file {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
            TaskKind::Torrent(t) => {
                let session_opt = app.torrent_session.lock().unwrap().clone();
                        let handle_opt = t.handle.lock().unwrap().clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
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

#[cfg(test)]
fn task_json(entry: &TaskEntry) -> serde_json::Value {
    task_json_with(entry, &current_settings())
}
/// settings 由调用方整表克隆一次传入：界面 350ms 轮询整表时，
/// 旧版每个任务克隆 2–3 份完整 Settings（分类表/站点记忆全套）。
fn task_json_with(entry: &TaskEntry, settings: &Settings) -> serde_json::Value {
    match &entry.kind {
        TaskKind::Http(t) => {
            let downloaded = t.downloaded.load(Ordering::SeqCst);
            let total = t.total.load(Ordering::SeqCst);
            let state = *t.state.lock().unwrap();
            // 下载中且最近 3 秒有数据进来：重试红字是过期的，不下发给界面
            let recent_progress = t.last_progress.lock().unwrap().elapsed() < Duration::from_secs(3);
            let shown_error = {
                if state == TaskState::Done {
                    None // 已完成绝不显示红字（兜底层）
                } else {
                    let err = t.error.lock().unwrap().clone();
                    match err {
                        Some(_e) if state == TaskState::Downloading && recent_progress => None,
                        other => other,
                    }
                }
            };
            let (active_segments, total_segments) = {
                let segs = t.segments.lock().unwrap();
                (segs.iter().filter(|sg| sg.active.load(Ordering::SeqCst) && sg.remaining() > 0).count(),
                 segs.len())
            };
            let expected_sha256 = t.expected_sha256.lock().unwrap().clone();
            let hash_sha256 = t.hash_sha256.lock().unwrap().clone();
            let hash_ok: serde_json::Value = match (&expected_sha256, &hash_sha256) {
                (Some(exp), Some(actual)) => serde_json::json!(exp == actual),
                _ => serde_json::Value::Null,
            };
            let stored_category = t.category.lock().unwrap().clone();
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
            // 同 snapshot：锁先克隆再组装，避免同一表达式重复锁同一把锁自死锁
            let name = t.name.lock().unwrap().clone();
            let path = t.path.lock().unwrap().as_ref().map(|p| p.to_string_lossy().into_owned());
            let notice = t.notice.lock().unwrap().clone();
            let save_dir = t.save_dir.lock().unwrap().clone();
            let seg_detail: Vec<_> = t.segments.lock().unwrap().iter().map(|sg| serde_json::json!({
                "start": sg.start,
                "end": sg.end.load(Ordering::SeqCst),
                "done": sg.done.load(Ordering::SeqCst),
                "active": sg.active.load(Ordering::SeqCst),
            })).collect();
            let category = if stored_category.is_empty() {
                settings.match_category(&name).name
            } else { stored_category };
            let segment_mode = if matches!(state, TaskState::Downloading | TaskState::Probing) {
                t.segment_mode.lock().unwrap().clone()
            } else {
                settings.segment_mode.clone()
            };
            let threads_limit = if matches!(state, TaskState::Downloading | TaskState::Probing) {
                t.threads_limit.load(Ordering::SeqCst)
            } else {
                settings.threads
            };
            serde_json::json!({
                "id": entry.id, "kind": "http", "url": t.url,
                "name": name,
                "state": state.as_str(),
                "downloaded": downloaded, "total": total,
                "speed": speed,
                "eta": if speed > 0.0 && total > downloaded { ((total - downloaded) as f64 / speed) as u64 } else { 0 },
                "segments": t.segments_created.load(Ordering::SeqCst),
                "url": t.url,
                "seg_detail": seg_detail,
                "error": shown_error,
                "notice": notice,
                "path": path,
                "elapsed_sec": t.clock.elapsed_secs(),
                "category": category,
                "finished_at": t.finished_at.load(Ordering::SeqCst),
                "save_dir": save_dir,
                "speed_limit_kbps": t.speed_limit_kbps.load(Ordering::SeqCst),
                "scheduled_at": t.scheduled_at.load(Ordering::SeqCst),
                "hash_sha256": hash_sha256,
                "expected_sha256": expected_sha256,
                "hash_ok": hash_ok,
                "active_connections": t.active_connections.load(Ordering::SeqCst),
                "active_segments": active_segments,
                "total_segments": total_segments,
                "segment_mode": segment_mode,
                "threads_limit": threads_limit,
                "auto_retry_count": t.auto_retry_count.load(Ordering::SeqCst),
                "next_retry_at": t.next_retry_at.load(Ordering::SeqCst),
                "slow_evictions": t.slow_evictions.load(Ordering::SeqCst),
                "tail_steals": t.tail_steals.load(Ordering::SeqCst),
                "sequential_mode": t.sequential_mode.load(Ordering::SeqCst),
            })
        }
        TaskKind::Torrent(t) => {
            let handle = t.handle.lock().unwrap().clone();
            let (mut downloaded, mut total, mut speed, mut up_speed, mut uploaded, mut finished) =
                (t.cached_downloaded.load(Ordering::SeqCst), t.cached_total.load(Ordering::SeqCst), 0f64, 0f64, 0u64, false);
            let mut active_peers = 0usize;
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
                    active_peers = live.snapshot.peer_stats.live;
                }
                if finished && state == TaskState::Downloading {
                    t.clock.stop();
                    if t.finished_at.load(Ordering::SeqCst) == 0 {
                        t.finished_at.store(now_unix(), Ordering::SeqCst);
                    }
                    state = TaskState::Done;
                    *t.error.lock().unwrap() = None;
                    *t.state.lock().unwrap() = TaskState::Done;
                }
            }
            let torrent_category = {
                let c = t.category.lock().unwrap().clone();
                if c.is_empty() { settings.match_category(&t.name.lock().unwrap()).name } else { c }
            };
            serde_json::json!({
                "id": entry.id, "kind": "torrent", "url": t.url,
                "name": t.name.lock().unwrap().clone(),
                "state": state.as_str(),
                "downloaded": downloaded, "total": total,
                "speed": speed, "up_speed": up_speed, "uploaded": uploaded,
                "eta": if speed > 0.0 && total > downloaded { ((total - downloaded) as f64 / speed) as u64 } else { 0 },
                "url": t.url,
                "uploaded": uploaded,
                "error": if state == TaskState::Done { None } else { t.error.lock().unwrap().clone() },
                "path": t.path.lock().unwrap().clone(),
                "notice": if finished && !t.seed_stopped.load(Ordering::SeqCst) {
                    Some("下完了，正在做种（上传分享）。不想做种可以暂停或删除任务。".to_string())
                } else if finished {
                    Some("下完了，已按做种设置停止做种。".to_string())
                } else { None },
                "elapsed_sec": t.clock.elapsed_secs(),
                "category": torrent_category,
                "finished_at": t.finished_at.load(Ordering::SeqCst),
                "seeding": finished && !t.seed_stopped.load(Ordering::SeqCst),
                "save_dir": t.save_dir.lock().unwrap().clone(),
                "speed_limit_kbps": t.speed_limit_kbps.load(Ordering::SeqCst),
                "scheduled_at": t.scheduled_at.load(Ordering::SeqCst),
                "hash_sha256": serde_json::Value::Null,
                "expected_sha256": serde_json::Value::Null,
                "hash_ok": serde_json::Value::Null,
                "active_connections": active_peers,
                "active_segments": 0,
                "total_segments": 0,
                "segment_mode": settings.segment_mode.clone(),
                "threads_limit": settings.threads,
                "auto_retry_count": t.auto_retry_count.load(Ordering::SeqCst),
                "next_retry_at": t.next_retry_at.load(Ordering::SeqCst),
                "bt_listen_port": app().bt_listen_port.load(Ordering::SeqCst),
            })
        }
    }
}

// ---------- 本地网页界面服务 ----------
const UI_HTML: &str = include_str!("../ui/ui.html");

thread_local! {
    static CURRENT_ORIGIN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
/// CORS 只允许无 Origin（非浏览器客户端）或 localhost 来源；允许时回显该 Origin，绝不用 *。
fn allowed_origin(origin: Option<&str>) -> Option<String> {
    let origin = origin?;
    let rest = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"))?;
    let host = rest.split(['/', ':']).next().unwrap_or("");
    if matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        Some(origin.to_string())
    } else {
        None
    }
}
fn json_response(v: serde_json::Value) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_vec(&v).unwrap_or_default();
    let mut resp = tiny_http::Response::from_data(body)
        .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap());
    let origin = CURRENT_ORIGIN.with(|o| o.borrow().clone());
    if let Some(origin) = origin {
        if let Ok(h) = tiny_http::Header::from_bytes(&b"Access-Control-Allow-Origin"[..], origin.as_bytes()) {
            resp = resp.with_header(h);
        }
    }
    resp
}
fn json_status(v: serde_json::Value, status: u16) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    json_response(v).with_status_code(status)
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
        expected_sha256: body["expected_sha256"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        allow_duplicate: body["allow_duplicate"].as_bool().unwrap_or(false),
    }
}
/// Tracker 更新结果：差异据实回报，界面不再每次都喊「已全部更新」。
struct TrackerUpdate {
    count: usize,
    added: usize,
    removed: usize,
    unchanged: usize,
    source: &'static str,
    failed_sources: usize,
    updated_at: u64,
}

/// 从公开列表拉 Tracker 更新（ngosang/trackerslist best 列表，GitHub 原始文件+jsDelivr 镜像兜底）。
/// 成功替换并返回与旧列表的差异；失败保留旧列表并报错。
fn parse_trackers(text: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    text.lines().map(|l| l.trim().to_string())
        .filter(|l| {
            (l.starts_with("udp://") || l.starts_with("http://") || l.starts_with("https://")
                || l.starts_with("ws://") || l.starts_with("wss://"))
                && l.contains("/announce") && l.len() <= 256 && seen.insert(l.clone())
        })
        .take(200)
        .collect()
}
fn fetch_tracker_source(url: &str) -> Result<Vec<String>, String> {
    // 单源连接 5 秒、总时限 15 秒，不再串行干等几十秒
    let ag = agent_timed_for_url(5, 15, url);
    let resp = ag.get(url).header("User-Agent", ua_preset("chrome").as_str()).call()
        .map_err(|e| friendly_http_error(&e))?;
    if resp.status().as_u16() >= 400 {
        return Err(format!("Tracker 列表服务器返回 {}", resp.status().as_u16()));
    }
    let mut reader = resp.into_body().into_reader();
    let mut text = String::new();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if text.len() + n > 512 * 1024 {
                    return Err("Tracker 列表太大，不像正常列表。".into());
                }
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            Err(e) => return Err(format!("读取 Tracker 列表失败：{e}")),
        }
    }
    let trackers = parse_trackers(&text);
    if trackers.len() < 5 {
        return Err("拉到的 Tracker 列表内容不对（条数太少）。".into());
    }
    Ok(trackers)
}
fn update_trackers() -> Result<TrackerUpdate, String> {
    // 两源并行竞速，先成功者胜；总等待封顶 16 秒
    // v0.2.9 多镜像竞速：cdn.jsdelivr 实测 403、raw 国内常不通，单靠两源必失败
    let urls = [
        "https://fastly.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best.txt",
        "https://gcore.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best.txt",
        "https://testingcf.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best.txt",
        "https://cdn.statically.io/gh/ngosang/trackerslist/master/trackers_best.txt",
        "https://cdn.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best.txt",
        "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt",
    ];
    let (tx, rx) = std::sync::mpsc::channel::<(&'static str, Result<Vec<String>, String>)>();
    for url in urls {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((url, fetch_tracker_source(url)));
        });
    }
    drop(tx);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut failed_sources = 0usize;
    let mut last_err = String::new();
    let mut all_errs: Vec<String> = Vec::new();
    loop {
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() { break; }
        match rx.recv_timeout(wait) {
            Ok((url, Ok(trackers))) => {
                let count = trackers.len();
                let app = app();
                let (added, removed, unchanged) = {
                    let mut s = app.settings.lock().unwrap();
                    let old: std::collections::HashSet<String> = s.bt_trackers.lines()
                        .map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
                    let new: std::collections::HashSet<String> = trackers.iter().cloned().collect();
                    let added = new.difference(&old).count();
                    let removed = old.difference(&new).count();
                    let unchanged = new.intersection(&old).count();
                    if added + removed > 0 {
                        s.bt_trackers = trackers.join("\n");
                        save_settings(&s);
                    }
                    (added, removed, unchanged)
                };
                let source = if url.contains("statically") { "Statically 镜像" }
                    else if url.contains("jsdelivr") { "jsDelivr 镜像" } else { "GitHub 原始列表" };
                return Ok(TrackerUpdate {
                    count, added, removed, unchanged, source, failed_sources,
                    updated_at: now_unix(),
                });
            }
            Ok((url, Err(e))) => {
                failed_sources += 1;
                let host = url.split('/').nth(2).unwrap_or(url);
                all_errs.push(format!("{host}：{e}"));
                last_err = e;
                if failed_sources >= urls.len() { break; }
            }
            Err(_) => break,
        }
    }
    if all_errs.is_empty() { all_errs.push("拉取超时（来源太慢）".into()); }
    let _ = last_err;
    Err(format!("更新 Tracker 失败，已保留原来的列表。{} 个来源都没拉到：{}",
        failed_sources.max(all_errs.len()), all_errs.join("；")))
}

fn handle_request(mut req: tiny_http::Request) {
    let app = app();
    let url = req.url().to_string();
    let method = req.method().as_str().to_string();
    let path = url.split('?').next().unwrap_or("/").to_string();
    let origin_header = req.headers().iter()
        .find(|h| h.field.to_string().eq_ignore_ascii_case("origin"))
        .map(|h| h.value.as_str().to_string());
    let cors_origin = allowed_origin(origin_header.as_deref());
    CURRENT_ORIGIN.with(|o| *o.borrow_mut() = cors_origin.clone());
    if method == "OPTIONS" {
        // 预检不带 token，只验 Origin：无 Origin 或 localhost 才放行
        if origin_header.is_some() && cors_origin.is_none() {
            let _ = req.respond(tiny_http::Response::empty(403));
            return;
        }
        let mut resp = tiny_http::Response::empty(204)
            .with_header(tiny_http::Header::from_bytes(&b"Access-Control-Allow-Methods"[..], &b"GET,POST,OPTIONS"[..]).unwrap())
            .with_header(tiny_http::Header::from_bytes(&b"Access-Control-Allow-Headers"[..], &b"Content-Type, X-BlankDown-Token"[..]).unwrap());
        if let Some(origin) = &cors_origin {
            if let Ok(h) = tiny_http::Header::from_bytes(&b"Access-Control-Allow-Origin"[..], origin.as_bytes()) {
                resp = resp.with_header(h);
            }
        }
        let _ = req.respond(resp);
        return;
    }
    // 所有 /api 必须带 token（header X-BlankDown-Token 或 ?token=），且 Origin 必须是本机
    if path.starts_with("/api") {
        if origin_header.is_some() && cors_origin.is_none() {
            let _ = req.respond(json_status(serde_json::json!({"ok": false, "error": "来源不允许"}), 403));
            return;
        }
        let header_token = req.headers().iter()
            .find(|h| h.field.to_string().eq_ignore_ascii_case("x-blankdown-token"))
            .map(|h| h.value.as_str().to_string());
        let query_token = url.split('?').nth(1).and_then(|q| {
            q.split('&').find_map(|kv| kv.strip_prefix("token=")).map(|v| percent_decode(v))
        });
        let given = header_token.or(query_token).unwrap_or_default();
        if !token_matches(&given) {
            let _ = req.respond(json_status(serde_json::json!({"ok": false, "error": "未授权：缺少或错误的 token"}), 401));
            return;
        }
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/") => {
            let _ = req.respond(
                tiny_http::Response::from_string(UI_HTML)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap()),
            );
        }
        ("GET", "/api/tasks") => {
            // 先克隆任务表与设置再组装：350ms 轮询全程占任务表锁会堵加任务/暂停
            let entries: Vec<Arc<TaskEntry>> = app.tasks.lock().unwrap().clone();
            let settings = current_settings();
            let tasks: Vec<_> = entries.iter().map(|t| task_json_with(t, &settings)).collect();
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
            let mut v = serde_json::to_value(&s).unwrap();
            // 代理留空时说明实际走哪：manual 手动 / system_env 系统环境变量 / none 直连（不下发代理密码）
            let (_effective, source) = effective_proxy(&s.proxy_url);
            v["proxy_effective_source"] = serde_json::json!(source);
            v["bt_listen_port"] = serde_json::json!(app.bt_listen_port.load(Ordering::SeqCst));
            let _ = req.respond(json_response(v));
        }
        ("POST", "/api/trackers/update") => {
            match update_trackers() {
                Ok(u) => {
                    let trackers = current_settings().bt_trackers;
                    let _ = req.respond(json_response(serde_json::json!({
                        "ok": true, "count": u.count, "bt_trackers": trackers,
                        "added": u.added, "removed": u.removed, "unchanged": u.unchanged,
                        "source": u.source, "failed_sources": u.failed_sources,
                        "updated_at": u.updated_at,
                    })));
                }
                Err(e) => {
                    let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e})));
                }
            }
        }
        ("POST", "/api/settings") => {
            let body = read_body(&mut req);
            let mut err: Option<String> = None;
            {
                // 先改副本，全部校验通过才提交落盘，防部分保存/竞态
                let mut s = app.settings.lock().unwrap().clone();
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
                if let Some(v) = body["bt_trackers"].as_str() { s.bt_trackers = v.chars().take(65536).collect(); }
                if let Some(v) = body["segment_mode"].as_str() { s.segment_mode = v.to_string(); }
                s.ua_speed_test = true; // v0.2.9 智能适配自带测速，旧开关字段忽略
                if let Some(v) = body["threads_auto"].as_bool() { s.threads_auto = v; }
                if let Some(v) = body["fixed_segments"].as_u64() { s.fixed_segments = v as usize; }
                if let Some(v) = body["low_battery_percent"].as_u64() { s.low_battery_percent = v; }
                if let Some(obj) = body["ua_host_memory"].as_object() {
                    s.ua_host_memory = obj.iter()
                        .filter_map(|(k, v)| v.as_str().map(|v| (k.to_lowercase(), v.to_string())))
                        .collect();
                }
                if let Some(v) = body["retry_interval_secs"].as_u64() { s.retry_interval_secs = v; }
                if let Some(v) = body["follow_last_dir"].as_bool() { s.follow_last_dir = v; }
                if let Some(v) = body["last_save_dir"].as_str() { s.last_save_dir = v.trim().to_string(); }
                if let Some(v) = body["silent_download"].as_bool() { s.silent_download = v; }
                if let Some(v) = body["auto_open_on_complete"].as_bool() { s.auto_open_on_complete = v; }
                if let Some(v) = body["auto_install_apk"].as_bool() { s.auto_install_apk = v; }
                if let Some(v) = body["hash_check"].as_bool() { s.hash_check = v; }
                if let Some(v) = body["wifi_only"].as_bool() { s.wifi_only = v; }
                if let Some(v) = body["low_battery_stop"].as_bool() { s.low_battery_stop = v; }
                if let Some(v) = body["network_auto_retry"].as_bool() { s.network_auto_retry = v; }
                // clipboard_extensions 接受数组或逗号分隔字符串
                if let Some(v) = body["clipboard_extensions_set"].as_bool() {
                    s.clipboard_extensions_set = v;
                }
                if body.get("clipboard_extensions").is_some() {
                    // 界面明确提交了列表（含空=全部），标记为已设置
                    s.clipboard_extensions_set = true;
                    if let Some(arr) = body["clipboard_extensions"].as_array() {
                        s.clipboard_extensions = arr.iter().filter_map(|e| e.as_str().map(|x| x.to_string())).collect();
                    } else if let Some(v) = body["clipboard_extensions"].as_str() {
                        s.clipboard_extensions = v.split([',', '，', ' ', ';']).map(|x| x.to_string()).collect();
                    }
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
                if err.is_none() {
                    save_settings(&s);
                    *app.settings.lock().unwrap() = s;
                }
            }
            // 全局/上传限速运行时改：直链原子共享值 + 种子会话限速器，立刻生效
            apply_runtime_limits();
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
            // 清理已完成种子先停做种，再删记录
            let seeding: Vec<Arc<TorrentTask>> = app.tasks.lock().unwrap().iter().filter_map(|e| match &e.kind {
                TaskKind::Torrent(t) if *t.state.lock().unwrap() == TaskState::Done
                    || (include_error && *t.state.lock().unwrap() == TaskState::Error) => Some(t.clone()),
                _ => None,
            }).collect();
            for t in &seeding {
                stop_torrent_engine(t);
            }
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
                remember_dismissed(&p);
            }
            *app.clipboard_notice.lock().unwrap() = None;
            let seen = app.clipboard_seen.lock().unwrap().clone();
            if !seen.is_empty() {
                remember_dismissed(&seen);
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
    // 重复 nativeStart（Activity 重建）不重复起服务、不漂移端口
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let _ = core_token(); // 启动生成 token 写 core-token.txt，安卓侧读同一文件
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
        global_limit_tick(); // 全局限速直链+种子合计
    });
    // 启动时自动继续未完成（设置开启时）：只续已暂停的，失败的不自动重试
    if current_settings().resume_on_start {
        let seed_enabled = current_settings().bt_seed_enabled;
        let ids: Vec<u64> = app.tasks.lock().unwrap().iter().filter_map(|e| {
            let resume = match &e.kind {
                TaskKind::Http(t) => *t.state.lock().unwrap() == TaskState::Paused,
                // 已完成种子重启后继续做种（设置允许时）
                TaskKind::Torrent(t) => *t.state.lock().unwrap() == TaskState::Paused
                    || (*t.state.lock().unwrap() == TaskState::Done && seed_enabled),
            };
            if resume { Some(e.id) } else { None }
        }).collect();
        for id in ids {
            resume_task(id);
        }
    }
    // 17890 被旧进程占着时先重试几轮（旧进程可能正在退出），实在不行随机端口，
    // 并把实际端口写 data_dir/core-port.txt，安卓侧读它跟随，不再对着死端口喊没响应。
    let mut bound = None;
    for attempt in 0..10 {
        match tiny_http::Server::http(("127.0.0.1", PORT)) {
            Ok(s) => { bound = Some(s); break; }
            Err(_) => {
                if attempt < 9 { std::thread::sleep(Duration::from_millis(300)); }
            }
        }
    }
    let server = Arc::new(match bound {
        Some(s) => s,
        None => tiny_http::Server::http(("127.0.0.1", 0)).expect("bind"),
    });
    if let tiny_http::ListenAddr::IP(addr) = server.server_addr() {
        let _ = std::fs::write(data_dir().join("core-port.txt"), addr.port().to_string());
    }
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
    // 桌面 ui 同源带 token 打开，ui 侧从 ?token= 取了带到 /api 请求上
    let url = format!("http://127.0.0.1:{PORT}/?token={}", core_token());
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
        // 旧设置没设过剪贴板扩展名：预置常用一批；UA 默认智能；Tracker 预置
        assert_eq!(s.clipboard_extensions, default_clipboard_extensions());
        assert!(!s.clipboard_extensions_set);
        assert_eq!(s.user_agent, "smart");
        assert!(s.bt_trackers.contains("tracker.opentrackr.org"));
        assert_eq!(s.segment_mode, "smart");
        assert_eq!(s.fixed_segments, 32);
        assert_eq!(s.low_battery_percent, 20);
        assert!(s.last_save_dir.is_empty());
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
    fn distinguishing_tag_ignores_ip_host() {
        // IP 主机不是版本号；路径里的版本仍要认
        assert_eq!(distinguishing_tag("http://127.0.0.1:8080/file.bin"), None);
        assert_eq!(
            distinguishing_tag("http://127.0.0.1:8080/app-1.2.3.apk"),
            Some("v1.2.3".into())
        );
        assert_eq!(
            distinguishing_tag("https://example.com/releases/v0.2.12/app.apk"),
            Some("v0.2.12".into())
        );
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
        // 预置列表：apk/zip 放行，冷门扩展名不放行
        assert!(s.clipboard_link_allowed("https://example.com/a.apk"));
        assert!(!s.clipboard_link_allowed("https://example.com/a.xyz"));
        // 用户选“全部都提示”：空列表+已设置标记，全放行
        s.clipboard_extensions = Vec::new();
        s.clipboard_extensions_set = true;
        s.normalize();
        assert!(s.clipboard_extensions.is_empty());
        assert!(s.clipboard_link_allowed("https://example.com/a.zip"));
        assert!(s.clipboard_link_allowed("https://example.com/a.xyz"));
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
            expected_sha256: Some("a".repeat(64)), category: "压缩包".into(),
            part_path: Some("/tmp/x/a.zip.part.7".into()),
            validator_value: Some("\"v1\"".into()), validator_is_etag: true, validator_restarts: 1,
        }];
        let backup = make_backup(&s, &tasks);
        let (settings, parsed) = parse_backup(&backup).unwrap();
        assert_eq!(settings.unwrap().threads, 4);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].speed_limit_kbps, 512);
        assert_eq!(parsed[0].scheduled_at, 9999999999);
        assert_eq!(parsed[0].validator_value.as_deref(), Some("\"v1\""));
        assert!(parsed[0].validator_is_etag);
        assert_eq!(parsed[0].validator_restarts, 1);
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

    #[test]
    fn smart_floor_and_next_allowed() {
        // 保底：上限 32→8、上限 4→4、conn_cap 3→3、无上限标记 0 不压保底
        assert_eq!(smart_floor(32, 0), 8);
        assert_eq!(smart_floor(4, 0), 4);
        assert_eq!(smart_floor(32, 3), 3);
        assert_eq!(smart_floor(1, 0), 1);
        // 平台期停在保底不掉；掉速回收也不低于保底
        assert_eq!(smart_next_allowed(8, 8, 32, false, 100.0, Some(100.0)), 8);
        assert_eq!(smart_next_allowed(8, 8, 32, false, 50.0, Some(100.0)), 8);
        assert_eq!(smart_next_allowed(20, 8, 32, false, 50.0, Some(100.0)), 19);
        // 涨速照常往上限爬、封顶 32
        assert_eq!(smart_next_allowed(8, 8, 32, false, 200.0, Some(100.0)), 12);
        assert_eq!(smart_next_allowed(28, 8, 32, false, 200.0, Some(100.0)), 32);
        // 重试报错可临时降到保底以下；错误消失后平台期也立刻托回保底
        assert_eq!(smart_next_allowed(8, 8, 32, true, 0.0, Some(100.0)), 7);
        assert_eq!(smart_next_allowed(3, 8, 32, false, 100.0, Some(100.0)), 8);
        assert_eq!(smart_next_allowed(3, 8, 32, false, 0.0, Some(100.0)), 8);
        // conn_cap 压住保底与放行
        assert_eq!(smart_next_allowed(8, smart_floor(32, 3), 3, false, 200.0, Some(100.0)), 3);
    }
    #[test]
    fn initial_allowed_and_spare_worker() {
        // smart 按保底起步（自动上限 16 → 8，不再先放 4 等采样托回）
        assert_eq!(initial_allowed_workers("smart", 16), 8);
        assert_eq!(initial_allowed_workers("smart", 4), 4);
        assert_eq!(initial_allowed_workers("smart", 128), 8);
        // max/fixed 铺满上限
        assert_eq!(initial_allowed_workers("max", 16), 16);
        assert_eq!(initial_allowed_workers("fixed", 16), 16);
        // 备用位（下标 == allowed）不退出，超出的才回收
        assert!(!smart_worker_should_exit(0, 8));
        assert!(!smart_worker_should_exit(8, 8));
        assert!(smart_worker_should_exit(9, 8));
        assert!(!smart_worker_should_exit(1, 1));
        assert!(smart_worker_should_exit(2, 1));
    }
    #[test]
    fn retry_jitter_and_retry_after() {
        // 抖动有界且不同段错开（同刻失败不齐步重试）
        for seed in [0u64, 1, 192 * 1024, 6_000_000_000] {
            for attempt in 1..=5u32 {
                assert!(retry_jitter_ms(seed, attempt) <= 400);
            }
        }
        let spread: std::collections::HashSet<u64> =
            (0..16u64).map(|i| retry_jitter_ms(i * 1024 * 1024, 1)).collect();
        assert!(spread.len() > 8, "16 条连接抖动应基本错开，实际 {} 种", spread.len());
        // Retry-After：秒数认、封顶 60、日期形式/垃圾值忽略
        let mut h = ureq::http::HeaderMap::new();
        h.insert("retry-after", "7".parse().unwrap());
        assert_eq!(retry_after_secs(&h), Some(7));
        h.insert("retry-after", "3600".parse().unwrap());
        assert_eq!(retry_after_secs(&h), Some(60));
        h.insert("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap());
        assert_eq!(retry_after_secs(&h), None);
        assert_eq!(retry_after_secs(&ureq::http::HeaderMap::new()), None);
        // 起步低并发撞 429 不落盘记上限，防首请求限流把域名记成单连接 24 小时
        assert_eq!(rate_limit_persist_cap(1), None);
        assert_eq!(rate_limit_persist_cap(2), None);
        assert_eq!(rate_limit_persist_cap(3), Some(2));
        assert_eq!(rate_limit_persist_cap(4), Some(2));
        assert_eq!(rate_limit_persist_cap(9), Some(4));
        assert_eq!(rate_limit_persist_cap(16), Some(8));
    }
    #[test]
    fn segment_modes_initial_and_plan() {
        let mb = 1024 * 1024;
        // smart：中等文件也能多段，小文件单段
        assert_eq!(initial_segments(100 * 1024, 8, "smart", 32), 1);
        assert_eq!(initial_segments(4 * mb, 8, "smart", 32), 8);
        assert_eq!(initial_segments(64 * mb, 8, "smart", 32), 8);
        // v0.2.7 去封顶：13.5MB 设 32 线程初始就切 32 段（旧档位封死 8）
        assert_eq!(initial_segments(13_520_412, 32, "smart", 32), 32);
        assert_eq!(initial_segments(64 * mb, 128, "smart", 32), 128);
        // max：铺满 min(线程, 大小/96KB)
        assert_eq!(initial_segments(4 * mb, 128, "max", 32), (4 * mb / MIN_SPLIT_MAX) as usize);
        assert_eq!(initial_segments(1024 * mb, 16, "max", 32), 16);
        // fixed：按用户段数
        assert_eq!(initial_segments(64 * mb, 8, "fixed", 32), 32);
        assert_eq!(initial_segments(64 * mb, 8, "fixed", 1), 1);
        // plan 总段数恰好 n 且首尾相接
        for (total, done, n) in [(64 * mb, 0, 32), (10 * mb + 123, 999, 7), (mb, 0, 3), (1000, 10, 32)] {
            let (first_end, rest) = plan_segment_bounds(total, done, n);
            assert_eq!(rest.len() + 1, n, "total={total} n={n}");
            let mut prev = first_end;
            for (start, end) in &rest {
                assert_eq!(*start, prev);
                assert!(end > start);
                prev = *end;
            }
            assert_eq!(prev, total);
        }
    }

    #[test]
    fn settings_new_fields_clamp_and_migration() {
        let mut s: Settings = serde_json::from_str(
            r#"{"threads":999,"segment_mode":"bogus","fixed_segments":999,"low_battery_percent":1,"user_agent":"chrome","clipboard_extensions":[],"clipboard_extensions_set":true,"bt_trackers":""}"#,
        ).unwrap();
        s.normalize();
        assert_eq!(s.threads, 128);
        assert_eq!(s.segment_mode, "smart");
        assert_eq!(s.fixed_segments, 128);
        assert_eq!(s.low_battery_percent, 5);
        assert_eq!(s.user_agent, "chrome"); // 旧设置显式 chrome 保持
        assert!(s.clipboard_extensions.is_empty()); // 用户选全部不被预置覆盖
        assert!(s.bt_trackers.is_empty()); // 显式清空 tracker 不被预置覆盖
        let mut s2 = Settings::default();
        s2.low_battery_percent = 999;
        s2.fixed_segments = 0;
        s2.normalize();
        assert_eq!(s2.low_battery_percent, 95);
        assert_eq!(s2.fixed_segments, 1);
    }

    #[test]
    fn ua_smart_candidates_and_memory() {
        let mut s = Settings::default();
        assert_eq!(s.user_agent, "smart");
        let keys: Vec<_> = s.ua_candidates(Some("example.com")).iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, vec!["chrome", "edge", "firefox", "safari", "blankdown"]);
        s.ua_host_memory.insert("example.com".into(), "firefox".into());
        let keys: Vec<_> = s.ua_candidates(Some("EXAMPLE.com")).iter().map(|(k, _)| *k).collect();
        assert_eq!(keys[0], "firefox"); // 记住的成功项排最前
        assert_eq!(keys.len(), 5);
        // 单选只给选定的，不偷偷换
        s.user_agent = "safari".into();
        let c = s.ua_candidates(Some("example.com"));
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0, "safari");
    }

    #[test]
    fn rescue_and_speed_test_and_host_cap() {
        // 慢段救援：低于中位数 40% 且拖尾 >10s 才救，同段 10s 内不重复
        assert!(should_rescue(100_000, 1_000_000, 2_000_000, None));
        assert!(!should_rescue(500_000, 1_000_000, 2_000_000, None));
        assert!(!should_rescue(100_000, 1_000_000, 500_000, None)); // 拖尾 5s 不救
        assert!(!should_rescue(100_000, 1_000_000, 2_000_000, Some(3)));
        assert_eq!(median_u64(vec![100, 300, 200]), 200);
        // 测速开关默认关、小文件不测、7 天内不重测
        let mut s = Settings::default();
        // v0.2.9 智能适配自带测速，不用开开关
        assert!(ua_speed_test_needed(&s, Some("example.com"), 64 * 1024 * 1024));
        assert!(!ua_speed_test_needed(&s, Some("example.com"), 1024 * 1024));
        assert!(ua_speed_test_needed(&s, Some("example.com"), 64 * 1024 * 1024));
        s.ua_host_memory_at.insert("example.com".into(), now_unix());
        assert!(!ua_speed_test_needed(&s, Some("example.com"), 64 * 1024 * 1024));
        // 域名并发上限过期失效
        s.host_conn_caps.insert("example.com".into(), HostConnCap { cap: 4, until: now_unix() + 3600 });
        assert_eq!(host_conn_cap(&s, "https://example.com/a.zip"), Some(4));
        s.host_conn_caps.insert("example.com".into(), HostConnCap { cap: 4, until: 1 });
        assert_eq!(host_conn_cap(&s, "https://example.com/a.zip"), None);
        s.normalize();
        assert!(s.host_conn_caps.is_empty());
        // Tracker 解析去重过滤
        let t = parse_trackers("udp://a:1/announce\nudp://a:1/announce\n垃圾\nhttp://b/announce\n");
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn category_traversal_blocked() {
        let mut s = Settings::default();
        s.download_dir = "/tmp/dl".into();
        s.categories.insert(0, Category { name: "x".into(), extensions: vec!["bin".into()], dir: "../../etc".into() });
        s.normalize();
        assert_eq!(s.category_dir(&s.match_category("a.bin")), PathBuf::from("/tmp/dl/etc"));
        assert_eq!(safe_relative_path("../.."), PathBuf::from("其他"));
        assert_eq!(safe_relative_path("a/../b"), PathBuf::from("a/b"));
    }

    #[test]
    fn content_range_and_bencode_validation() {
        assert_eq!(parse_content_range("bytes 100-199/1000"), Some((100, 199, Some(1000))));
        assert_eq!(parse_content_range("bytes 0-0/*"), Some((0, 0, None)));
        assert_eq!(parse_content_range("bytes */1000"), None);
        assert!(validate_bencode(b"d4:infod6:lengthi123eee").is_ok());
        assert!(validate_bencode(b"not a torrent").is_err());
        assert!(validate_bencode(b"d4:info").is_err());
        // 深嵌套 100 层被拦
        let mut deep = vec![b'd'];
        for _ in 0..100 { deep.extend_from_slice(b"1:ad"); }
        deep.extend_from_slice(b"1:ai1e");
        for _ in 0..101 { deep.push(b'e'); }
        assert!(validate_bencode(&deep).is_err());
    }

    #[test]
    fn link_extraction_uppercase_titled_v2() {
        assert!(valid_download_link("HTTPS://Example.COM/a.zip"));
        assert!(valid_download_link("magnet:?xt=urn:btmh:1220abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123"));
        assert!(valid_download_link("MAGNET:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"));
        let text = "好东西分享：HTTPS://example.com/A.ZIP 和 http://example.com/b.mp4。\n磁力 magnet:?xt=urn:btmh:1220abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123";
        let links = parse_import_links(text);
        assert_eq!(links.len(), 3);
        assert_eq!(links[0], "HTTPS://example.com/A.ZIP");
        assert_eq!(links[1], "http://example.com/b.mp4");
        assert!(links[2].starts_with("magnet:?xt=urn:btmh:"));
    }

    #[test]
    fn skip_by_size_and_finalize_no_overwrite() {
        let dir = temp_dir("skip-size");
        std::fs::write(dir.join("a.zip"), b"12345").unwrap();
        // 大小不一致不跳过
        match resolve_target(&dir, "a.zip", "https://example.com/a.zip", Some(999), "skip") {
            Target::Path(p) => assert_ne!(p, dir.join("a.zip")),
            Target::Skip(_) => panic!("大小不一致不应跳过"),
        }
        match resolve_target(&dir, "a.zip", "https://example.com/a.zip", Some(5), "skip") {
            Target::Skip(_) => {}
            Target::Path(_) => panic!("大小一致应跳过"),
        }
        // finalize rename 不覆盖已有文件
        let part = dir.join("b.zip.part.1");
        std::fs::write(&part, b"new").unwrap();
        std::fs::write(dir.join("b.zip"), b"old").unwrap();
        let actual = finalize_part(&part, &dir.join("b.zip"), "https://example.com/b.zip", Some(3), "rename").unwrap();
        assert_ne!(actual, dir.join("b.zip"));
        assert_eq!(std::fs::read(dir.join("b.zip")).unwrap(), b"old");
        assert_eq!(std::fs::read(&actual).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_bak_recovery() {
        let dir = temp_dir("atomic");
        let path = dir.join("data.json");
        atomic_write(&path, "{\"v\":1}").unwrap();
        atomic_write(&path, "{\"v\":2}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"v\":2}");
        // 主文件损坏回落 .bak
        std::fs::write(&path, "corrupt").unwrap();
        let v: serde_json::Value = parse_with_bak(&path).unwrap();
        assert_eq!(v["v"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validator_strong_weak_and_date_fallback() {
        // 强 ETag 优先
        let v = validator_from_headers(Some("\"abc\""), Some("Wed, 21 Oct 2015 07:28:00 GMT")).unwrap();
        assert!(v.is_etag && v.value == "\"abc\"");
        // 弱 ETag 不用，落日期退路
        let v = validator_from_headers(Some("W/\"abc\""), Some("Wed, 21 Oct 2015 07:28:00 GMT")).unwrap();
        assert!(!v.is_etag);
        // 只有弱 ETag = 无校验器
        assert!(validator_from_headers(Some("W/\"abc\""), None).is_none());
        // 都没有 = 无校验器
        assert!(validator_from_headers(None, None).is_none());
        assert!(validator_from_headers(Some("  "), Some("")).is_none());
    }

    #[test]
    fn validator_decision_capture_change_keep() {
        let a = Validator { value: "\"a\"".into(), is_etag: true };
        let b = Validator { value: "\"b\"".into(), is_etag: true };
        let d1 = Validator { value: "Wed, 21 Oct 2015 07:28:00 GMT".into(), is_etag: false };
        let d2 = Validator { value: "Thu, 22 Oct 2015 07:28:00 GMT".into(), is_etag: false };
        // 没保存、没字节 -> 保存；已有字节不补存（来源不同）
        assert_eq!(decide_validator(None, Some(&a), 0), ValidatorDecision::Capture);
        assert_eq!(decide_validator(None, Some(&a), 100), ValidatorDecision::Keep);
        // 同类一致 Keep，不一致 Changed（强 ETag 与日期都算）
        assert_eq!(decide_validator(Some(&a), Some(&a), 100), ValidatorDecision::Keep);
        assert_eq!(decide_validator(Some(&a), Some(&b), 100), ValidatorDecision::Changed);
        assert_eq!(decide_validator(Some(&d1), Some(&d2), 100), ValidatorDecision::Changed);
        // 异类：没字节可升级保存，已有字节不默默覆盖也不误报换版
        assert_eq!(decide_validator(Some(&d1), Some(&a), 0), ValidatorDecision::Capture);
        assert_eq!(decide_validator(Some(&d1), Some(&a), 100), ValidatorDecision::Keep);
        assert_eq!(decide_validator(Some(&a), Some(&d1), 100), ValidatorDecision::Keep);
        // 响应没校验器 -> Keep（维持现状）
        assert_eq!(decide_validator(Some(&a), None, 100), ValidatorDecision::Keep);
    }

    #[test]
    fn cors_origin_and_expected_hash() {
        assert!(allowed_origin(None).is_none());
        assert!(allowed_origin(Some("http://127.0.0.1:17890")).is_some());
        assert!(allowed_origin(Some("http://localhost:3000")).is_some());
        assert!(allowed_origin(Some("https://evil.example.com")).is_none());
        assert!(allowed_origin(Some("http://127.0.0.1.evil.com")).is_none());
        assert_eq!(normalize_expected_hash(&"A".repeat(64)), Some("a".repeat(64)));
        assert!(normalize_expected_hash("xyz").is_none());
        assert!(normalize_expected_hash(&"g".repeat(64)).is_none());
    }

    #[test]
    fn backup_redacts_secrets_and_preserves_task_fields() {
        let mut s = Settings::default();
        s.proxy_url = "http://user:secretpass@127.0.0.1:7890".into();
        let tasks = vec![SavedTask {
            id: 9, kind: "torrent".into(),
            url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
            headers: vec![("Cookie".into(), "session=abc".into())],
            name: "x".into(), path: Some("/tmp/dl/x".into()),
            total: 100, downloaded: 100, state: TaskState::Done,
            error: Some("Peer disconnected".into()), notice: None, segments: Vec::new(),
            active_ms: 1000, finished_at: 123, save_dir: Some("/tmp/dl".into()),
            speed_limit_kbps: 64, scheduled_at: 0, hash_sha256: None, auto_retry_count: 0,
            expected_sha256: None, category: "其他".into(), part_path: None,
            validator_value: None, validator_is_etag: false, validator_restarts: 0,
        }];
        let backup = make_backup(&s, &tasks);
        let text = backup.to_string();
        assert!(!text.contains("secretpass"));
        assert!(!text.contains("session=abc"));
        let (_settings, parsed) = parse_backup(&backup).unwrap();
        assert_eq!(parsed[0].path.as_deref(), Some("/tmp/dl/x"));
        assert_eq!(parsed[0].speed_limit_kbps, 64);
        // 已完成种子恢复清红字、path 保留
        let entry = entry_from_saved(parsed.into_iter().next().unwrap(), Some(99));
        match &entry.kind {
            TaskKind::Torrent(t) => {
                assert!(t.error.lock().unwrap().is_none());
                assert_eq!(t.path.lock().unwrap().as_deref(), Some("/tmp/dl/x"));
                assert_eq!(*t.state.lock().unwrap(), TaskState::Done);
            }
            _ => panic!("应为种子任务"),
        }
    }

    #[test]
    fn part_path_unique_per_task() {
        let p = Path::new("/tmp/dl/a.zip");
        assert_ne!(part_path_for(p, 1), part_path_for(p, 2));
        assert_ne!(sidecar_path_for(p, 1), sidecar_path_for(p, 2));
    }
    #[test]
    fn snapshot_saved_tasks_no_self_deadlock() {
        // v0.2.4 事故回归：snapshot 同一表达式对 t.path 锁两次自死锁，
        // 加任务卡死 save_tasks。定时任务不真下载，只验快照能返回。
        let id = add_http_opts(
            "https://example.com/deadlock-check.bin".into(),
            Vec::new(),
            AddOptions { scheduled_at: now_unix() + 3600, ..Default::default() },
        );
        let saved = snapshot_saved_tasks();
        assert!(saved.iter().any(|t| t.id == id));
        let _ = task_json(&find_task(id).unwrap());
    }

    #[test]
    fn proxy_bypass_localhost_and_no_proxy() {
        // localhost 永远直连，与 NO_PROXY 无关
        assert!(proxy_bypassed_for("localhost", Some(8080), ""));
        assert!(proxy_bypassed_for("127.0.0.1", Some(80), ""));
        assert!(proxy_bypassed_for("127.5.6.7", Some(80), ""));
        assert!(proxy_bypassed_for("::1", Some(80), ""));
        assert!(proxy_bypassed_for("[::1]", Some(80), ""));
        assert!(proxy_bypassed_for("foo.localhost", Some(80), ""));
        // NO_PROXY 域名后缀 / 点前缀 / 星号
        assert!(proxy_bypassed_for("example.com", Some(443), "example.com"));
        assert!(proxy_bypassed_for("www.example.com", Some(443), ".example.com"));
        assert!(proxy_bypassed_for("www.example.com", Some(443), "other.com, example.com"));
        assert!(!proxy_bypassed_for("badexample.com", Some(443), "example.com"));
        assert!(proxy_bypassed_for("anything.example", Some(80), "*"));
        // host:port 只豁免对上端口的
        assert!(proxy_bypassed_for("example.com", Some(8080), "example.com:8080"));
        assert!(!proxy_bypassed_for("example.com", Some(443), "example.com:8080"));
        // IPv4 CIDR
        assert!(proxy_bypassed_for("192.168.1.50", Some(80), "192.168.0.0/16"));
        assert!(!proxy_bypassed_for("10.0.0.50", Some(80), "192.168.0.0/16"));
        // 没命中走代理
        assert!(!proxy_bypassed_for("example.com", Some(443), ""));
        assert!(!proxy_bypassed_for("example.com", Some(443), "other.com"));
    }

    #[test]
    fn range_response_strict_validation() {
        // 完全一致才通过
        assert_eq!(validate_range_response(100, 200, 1000, Some((100, 199, Some(1000))), Some(100)), Ok(1000));
        // 起点撒谎
        assert!(validate_range_response(100, 200, 1000, Some((0, 99, Some(1000))), Some(100)).is_err());
        // 终点短一截（服务器擅自截断范围）
        assert!(validate_range_response(100, 200, 1000, Some((100, 150, Some(1000))), Some(51)).is_err());
        // 总长不一致 / 总长为 *
        assert!(validate_range_response(100, 200, 1000, Some((100, 199, Some(2000))), Some(100)).is_err());
        assert!(validate_range_response(100, 200, 1000, Some((100, 199, None)), Some(100)).is_err());
        // 体长不一致 / 没给体长
        assert!(validate_range_response(100, 200, 1000, Some((100, 199, Some(1000))), Some(99)).is_err());
        assert!(validate_range_response(100, 200, 1000, Some((100, 199, Some(1000))), None).is_err());
        // 没 Content-Range
        assert!(validate_range_response(100, 200, 1000, None, Some(100)).is_err());
        // 开区间 bytes=900- 终点必须是总长-1
        assert_eq!(validate_range_response(900, u64::MAX, 1000, Some((900, 999, Some(1000))), Some(100)), Ok(1000));
        assert!(validate_range_response(900, u64::MAX, 1000, Some((900, 950, Some(1000))), Some(51)).is_err());
        // 未知总长时以 Content-Range 总长为准
        assert_eq!(validate_range_response(0, 100, 0, Some((0, 99, Some(1000))), Some(100)), Ok(1000));
    }

    #[test]
    fn forbidden_classification_and_limit_clamp() {
        assert!(classify_403(2));   // 其他连接在收数据 = 限连接
        assert!(!classify_403(0));  // 没人收数据 = 真拒绝
        assert_eq!(clamp_speed_limit_kbps(0), 0);
        assert_eq!(clamp_speed_limit_kbps(1), 16);
        assert_eq!(clamp_speed_limit_kbps(16), 16);
        assert_eq!(clamp_speed_limit_kbps(512), 512);
        assert_eq!(kbps_to_bps(0), None);
        assert_eq!(kbps_to_bps(1).unwrap().get(), 16 * 1024);
        assert_eq!(kbps_to_bps(100).unwrap().get(), 100 * 1024);
        // 全局限速原子共享值运行时改
        sync_global_speed_limit(8);
        assert_eq!(global_speed_limit_kbps(), 16);
        sync_global_speed_limit(256);
        assert_eq!(global_speed_limit_kbps(), 256);
        sync_global_speed_limit(0);
        assert_eq!(global_speed_limit_kbps(), 0);
    }

    #[test]
    fn slow_evict_and_tail_steal_decisions() {
        // 慢连接：均速不到中位数 1/4、剩余大、观察够、同段剔除未满 2 次
        assert!(should_evict(100_000, 1_000_000, 4 * 1024 * 1024, 10.0, 0));
        assert!(should_evict(100_000, 1_000_000, 4 * 1024 * 1024, 10.0, 1));
        assert!(!should_evict(100_000, 1_000_000, 4 * 1024 * 1024, 10.0, 2)); // 同段最多剔 2 次
        assert!(!should_evict(300_000, 1_000_000, 4 * 1024 * 1024, 10.0, 0)); // 没慢到 1/4
        assert!(!should_evict(100_000, 1_000_000, 256 * 1024, 10.0, 0));       // 剩余不大
        assert!(!should_evict(100_000, 1_000_000, 4 * 1024 * 1024, 2.0, 0));   // 观察太短
        assert!(!should_evict(0, 1_000_000, 4 * 1024 * 1024, 10.0, 0));        // 停滞走空闲超时
        assert!(!should_evict(100_000, 0, 4 * 1024 * 1024, 10.0, 0));
        // 尾部抢占：最后 2%、剩余分段≤空闲连接、最慢段剩余够大
        assert!(should_tail_steal(990, 1000, 1, 3, 512 * 1024, false, 0));
        assert!(should_tail_steal(980, 1000, 2, 2, 512 * 1024, false, 1));
        assert!(!should_tail_steal(970, 1000, 1, 3, 512 * 1024, false, 0)); // 还没到最后 2%
        assert!(!should_tail_steal(990, 1000, 4, 3, 512 * 1024, false, 0)); // 剩余分段比空闲多
        assert!(!should_tail_steal(990, 1000, 1, 3, 64 * 1024, false, 0));  // 尾巴太小
        assert!(!should_tail_steal(990, 1000, 1, 3, 512 * 1024, true, 0));  // 已有重复段在抢
        assert!(!should_tail_steal(990, 1000, 1, 3, 512 * 1024, false, 2)); // 同段最多抢 2 次
        assert!(!should_tail_steal(990, 0, 1, 3, 512 * 1024, false, 0));
    }

    #[test]
    fn bt_listen_ranges_fallback_order() {
        let ranges = bt_listen_port_ranges();
        assert_eq!(ranges[0], 16881..16891);
        assert!(ranges.len() >= 3);
        for r in &ranges {
            assert!(r.start > 0 && r.end > r.start && r.end <= 65535);
        }
    }

    #[test]
    fn conn_layer_error_classification() {
        for kind in [std::io::ErrorKind::ConnectionReset, std::io::ErrorKind::ConnectionRefused,
                     std::io::ErrorKind::HostUnreachable, std::io::ErrorKind::BrokenPipe] {
            assert!(is_conn_layer_error(&ureq::Error::Io(std::io::Error::from(kind))), "{kind:?}");
        }
        assert!(!is_conn_layer_error(&ureq::Error::StatusCode(403)));
        assert!(!is_conn_layer_error(&ureq::Error::HostNotFound));
    }

    #[test]
    fn family_fallback_retries_after_reset() {
        // 本地服务：第一条连接直接 RST（模拟 VPN TUN 对某 IP 族重置），
        // 第二条正常回 HTTP。回退层应换族重试并成功，而不是原地报错。
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            // 第一条：不读请求直接关，接收缓冲有未读数据 -> 内核发 RST
            if let Ok((stream, _)) = listener.accept() {
                std::thread::sleep(Duration::from_millis(200));
                drop(stream);
            }
            // 第二条：正常响应
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = b"hello-fallback";
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        let url = format!("http://127.0.0.1:{port}/file.bin");
        let resp = call_with_family_fallback(&url, |ag| ag.get(&url).call())
            .expect("reset 后换族重试应成功");
        assert_eq!(resp.status().as_u16(), 200);
        let mut text = String::new();
        resp.into_body().into_reader().read_to_string(&mut text).unwrap();
        assert_eq!(text, "hello-fallback");
        let _ = server.join();
    }


    #[test]
    fn family_order_remembered_first() {
        assert_eq!(family_order(None), vec![ConnFamily::Any, ConnFamily::V4, ConnFamily::V6]);
        assert_eq!(family_order(Some(ConnFamily::V4)), vec![ConnFamily::V4, ConnFamily::Any, ConnFamily::V6]);
        assert_eq!(family_order(Some(ConnFamily::Any)), vec![ConnFamily::Any, ConnFamily::V4, ConnFamily::V6]);
    }

    /// 本地探测服务：HEAD 延迟 head_delay 且不带 Accept-Ranges（不给结论），
    /// Range 0-0 立刻回 206。返回 (端口, 请求计数)。
    fn spawn_probe_server(head_delay: Duration) -> (u16, Arc<AtomicUsize>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicUsize::new(0));
        let count2 = count.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let count = count2.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    count.fetch_add(1, Ordering::SeqCst);
                    if req.starts_with("HEAD") {
                        std::thread::sleep(head_delay);
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n");
                    } else {
                        let _ = stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1000000\r\nContent-Length: 1\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\nX");
                    }
                });
            }
        });
        (port, count)
    }

    #[test]
    fn probe_hedges_slow_head_with_range() {
        // HEAD 要 900ms 且不给结论：串行要 900ms+Range 往返，
        // 竞速应在 250ms 后并行发 Range，远早于 HEAD 返回就拿到结论。
        let (port, _count) = spawn_probe_server(Duration::from_millis(900));
        let url = format!("http://127.0.0.1:{port}/hedge-{}.bin", std::process::id());
        let started = Instant::now();
        let p = probe(&url, &[]).expect("竞速探测应成功");
        let elapsed = started.elapsed();
        assert!(p.range_ok && p.total == Some(1_000_000));
        assert!(elapsed < Duration::from_millis(700), "竞速探测耗时 {elapsed:?}，应远小于 HEAD 的 900ms");
    }

    #[test]
    fn probe_cache_skips_repeat_requests() {
        // HEAD 快速但不给结论：首次探测 HEAD+Range 两请求；
        // 60 秒内同链接再探直接用缓存，请求数不再涨。
        let (port, count) = spawn_probe_server(Duration::ZERO);
        let url = format!("http://127.0.0.1:{port}/cache-{}.bin", std::process::id());
        let p1 = probe(&url, &[]).expect("首次探测应成功");
        assert!(p1.range_ok);
        let after_first = count.load(Ordering::SeqCst);
        assert_eq!(after_first, 2, "首次探测应是 HEAD+Range 两请求");
        let started = Instant::now();
        let p2 = probe(&url, &[]).expect("缓存探测应成功");
        assert!(p2.range_ok && p2.total == Some(1_000_000));
        assert_eq!(count.load(Ordering::SeqCst), after_first, "缓存命中不应再发请求");
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    #[ignore = "外网手动计时：cargo test probe_external_timing -- --ignored --nocapture"]
    fn probe_external_timing() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let url = "https://mirrors.tuna.tsinghua.edu.cn/ubuntu-releases/24.04/ubuntu-24.04.4-desktop-amd64.iso";
        for i in 1..=3 {
            let started = Instant::now();
            match probe(url, &[]) {
                Ok(p) => println!("run{i}: {:?} total={:?} range={}", started.elapsed(), p.total, p.range_ok),
                Err(e) => println!("run{i}: {:?} err={e}", started.elapsed()),
            }
        }
    }
}
