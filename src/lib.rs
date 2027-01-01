#![recursion_limit = "256"]
//! BlankDown 留白下载器核心：直链多线程动态分段下载 + 种子/磁力下载，安卓原生界面后端。
//! 借鉴思路（代码自写）：IDM 动态分段/剪贴板识别、aria2 断点续传、
//! Motrix 简洁界面、FDM 自动分类、qBittorrent 做种信息。
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

mod conn_budget;
mod hash_stream;
mod mirror;

pub const PORT: u16 = 17890;
/// 本地服务实际监听端口（17890 被占时随机，bind 后写入；tracker relay 用它拼回环地址）
static CORE_PORT: AtomicU64 = AtomicU64::new(PORT as u64);
const MIN_SPLIT: u64 = 192 * 1024; // 智能模式最小段（128–256KB 量级，中等文件也能多段）
const MIN_SPLIT_MAX: u64 = 96 * 1024; // 极速模式最小段（64–128KB 量级）
const UA_BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const UA_ALT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0";

/// 全程只要未压缩字节：分段偏移与落盘文件一一对应。服务器无视时靠
/// Content-Encoding 识别兜底（gzip/deflate/br 单连接解压，zstd 明确报错），
/// 绝不把压缩流当文件写盘。
const ACCEPT_ENCODING_IDENTITY: &str = "identity, *;q=0";
/// 外部传入头里不许注入的保留头（大小写不敏感）：注入 Accept-Encoding
/// 会绕过 identity 策略，注入 Range/Host 等会污染分段账本。
fn is_reserved_header(name: &str) -> bool {
    matches!(name.trim().to_ascii_lowercase().as_str(),
        "accept-encoding" | "range" | "host" | "content-length" | "if-range"
        | "connection" | "transfer-encoding" | "content-encoding")
}
fn sanitize_external_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers.iter()
        .filter(|(k, v)| !is_reserved_header(k) && !k.trim().is_empty()
            && !v.contains(['\r', '\n']) && !k.contains(['\r', '\n', ':']))
        .cloned().collect()
}
/// 凭据类自定义头：跨 host 重定向时必须剥掉，防 Cookie/Authorization
/// 泄给第三方 CDN/跳转站（A4）。Referer 不剥（防盗链常靠它，且浏览器
/// 跨站跳转也带 origin 级 Referer）；只剥真凭据。
fn is_sensitive_header(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    matches!(n.as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "cookie2"
        | "x-api-key" | "api-key" | "apikey" | "x-auth-token" | "auth-token"
        | "x-access-token" | "access-token" | "x-session-id" | "x-csrf-token"
        | "x-xsrf-token")
        || n.contains("password") || n.contains("secret") || n.contains("credential")
}
/// 这一跳是否还能带凭据头：同 host 且不是 https→http 降级才行。
/// host 比对走 host_of（小写、去尾点）；解析不出 host 按跨域处理（剥）。
fn headers_may_carry_credentials(from_url: &str, to_url: &str) -> bool {
    let downgrade = from_url.to_ascii_lowercase().starts_with("https://")
        && to_url.to_ascii_lowercase().starts_with("http://");
    if downgrade {
        return false;
    }
    match (host_of(from_url), host_of(to_url)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}
/// 重定向一跳后的自定义头集合：跨 host/降级剥敏感头；剥掉的不恢复
/// （调用方把返回值作为下一跳的输入，跳回原 host 也不带回凭据）。
fn filter_headers_for_hop(headers: &[(String, String)], from_url: &str, to_url: &str)
    -> Vec<(String, String)> {
    if headers_may_carry_credentials(from_url, to_url) {
        headers.to_vec()
    } else {
        headers.iter().filter(|(k, _)| !is_sensitive_header(k)).cloned().collect()
    }
}
/// 手动跟重定向（探测/下载段/UA 测速共用，A4）：ureq 自动跟跳只按
/// SameHost 剥 Authorization，Cookie 与敏感自定义头会原样带到第三方；
/// 手动跟跳才能跨 host 全剥。make_req 负责按当前 URL+当前头集合发一跳
/// （Agent 必须 max_redirects(0)）；返回最终响应与最终 URL。
fn get_follow_redirects<F>(url: &str, extra: &[(String, String)], max_hops: usize, mut make_req: F)
    -> Result<(ureq::http::Response<ureq::Body>, String), String>
where F: FnMut(&str, &[(String, String)]) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let mut current = url.to_string();
    let mut active: Vec<(String, String)> = extra.to_vec();
    let mut visited = std::collections::HashSet::new();
    for _ in 0..=max_hops {
        if !visited.insert(current.clone()) {
            return Err("链接重定向成环了，下不了。复制链接到浏览器确认。".into());
        }
        let resp = make_req(&current, &active).map_err(|e| friendly_http_error(&e))?;
        let status = resp.status().as_u16();
        if [301, 302, 303, 307, 308].contains(&status) {
            if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
                let next = url::Url::parse(&current)
                    .and_then(|base| base.join(loc))
                    .map(|u| u.to_string()).unwrap_or_else(|_| loc.to_string());
                active = filter_headers_for_hop(&active, &current, &next);
                current = next;
                continue;
            }
        }
        return Ok((resp, current));
    }
    Err(format!("链接重定向太多次（超过 {max_hops} 跳），下不了。"))
}
/// 解析 Content-Encoding：返回非 identity 的编码链（小写、去参数）。
/// 无头/只有 identity 返回空 Vec。多个同名头与逗号列表都认。
fn content_encodings(headers: &ureq::http::HeaderMap) -> Vec<String> {
    let mut out = Vec::new();
    for v in headers.get_all("content-encoding") {
        if let Ok(v) = v.to_str() {
            for part in v.split(',') {
                let enc = part.trim().split(';').next().unwrap_or("").trim().to_ascii_lowercase();
                if !enc.is_empty() && enc != "identity" {
                    out.push(enc);
                }
            }
        }
    }
    out
}
/// 单一可解压编码（gzip/deflate 走 flate2、br 走纯 Rust brotli，均为单连接
/// 流式解压）；zstd（C 绑定交叉编译/体积风险，未引入）与多层编码返回 None，
/// 调用方明确报错，绝不写坏文件。不广告 br：Accept-Encoding 仍只要 identity，
/// 只兜服务器无视硬回，免得更多服务器回压缩流废掉 Range 分段。
fn decodable_encoding(encodings: &[String]) -> Option<&'static str> {
    match encodings {
        [e] if e == "gzip" || e == "x-gzip" => Some("gzip"),
        [e] if e == "deflate" => Some("deflate"),
        [e] if e == "br" => Some("br"),
        _ => None,
    }
}
/// 按已判定的单一编码套流式解压 reader（下载段/种子拉取/tracker relay/scrape 共用）。
/// enc=None 原样透传；截断/坏流以读错误暴露，不会干净收尾误判完成。
fn decode_reader<R: Read + Send + 'static>(enc: Option<&str>, raw: R) -> Box<dyn Read + Send> {
    match enc {
        Some("gzip") => Box::new(flate2::read::GzDecoder::new(raw)),
        Some("br") => Box::new(brotli::Decompressor::new(raw, 4096)),
        Some(_) => Box::new(flate2::read::ZlibDecoder::new(raw)),
        None => Box::new(raw),
    }
}
/// Content-Length 严格解析（B2 三方对账的声明侧）：多个同名头/逗号列表
/// 全部值必须相同且为纯数字，否则报文定界无效返回 Err（RFC 9112 §6.3），
/// 调用方拒绝写盘重试，绝不只取第一个蒙混。与 Transfer-Encoding 并存时
/// TE 优先、CL 忽略（返回 None 按 chunked/区间长收），防走私式错位。
fn content_length_header(headers: &ureq::http::HeaderMap) -> Result<Option<u64>, String> {
    if headers.contains_key("transfer-encoding") {
        return Ok(None);
    }
    let mut found: Option<u64> = None;
    for v in headers.get_all("content-length") {
        let v = v.to_str().map_err(|_| "Content-Length 不是合法文本".to_string())?;
        for part in v.split(',') {
            let part = part.trim();
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("Content-Length 值不合法（{part}）"));
            }
            let n: u64 = part.parse().map_err(|_| "Content-Length 超出范围".to_string())?;
            match found {
                None => found = Some(n),
                Some(prev) if prev == n => {}
                Some(prev) => return Err(format!(
                    "Content-Length 重复且不一致（{prev} 与 {n}），响应定界不可信")),
            }
        }
    }
    Ok(found)
}
fn is_multipart_byteranges(content_type: Option<&str>) -> bool {
    content_type.map(|ct| ct.trim().to_ascii_lowercase()
        .starts_with("multipart/byteranges")).unwrap_or(false)
}
/// 入口 URL 规范化：中文域名→punycode、中文/空格路径→百分号编码、
/// 点段消解、host 去尾随点。只动 http/https；已编码的签名链接经
/// Url::parse 序列化保持 query 字节不变；解析失败回退原文。
fn normalize_http_url(raw: &str) -> String {
    let t = raw.trim();
    let lower = t.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return t.to_string();
    }
    match url::Url::parse(t) {
        Ok(mut u) => {
            if let Some(host) = u.host_str().map(|h| h.to_string()) {
                let trimmed = host.trim_end_matches('.');
                if trimmed != host && !trimmed.contains(':') && !trimmed.is_empty() {
                    let _ = u.set_host(Some(trimmed));
                }
            }
            u.to_string()
        }
        Err(_) => t.to_string(),
    }
}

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
    pub dir: String, // 绝对路径=指定目录；相对名=下载目录下子文件夹；空=用分类名
    #[serde(default)]
    pub is_fallback: bool, // 显式兜底类（P1-4）：没命中扩展名进它，不再靠最后一类/名字猜
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>, // 未知字段保留（P0-9）
}
pub fn default_categories() -> Vec<Category> {
    let mk = |name: &str, exts: &str| Category {
        name: name.into(),
        extensions: exts.split(',').map(|e| e.trim().to_string()).collect(),
        dir: String::new(),
        is_fallback: name == "其他",
        extra: Default::default(),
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

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct TaskTemplate {
    #[serde(default)] pub id: String,
    #[serde(default)] pub name: String,
    #[serde(default)] pub save_dir: String,
    #[serde(default)] pub category: String,
    #[serde(default)] pub speed_limit_kbps: u64,
    #[serde(default)] pub delay_mins: u64,
    #[serde(flatten, default)] pub extra: serde_json::Map<String, serde_json::Value>,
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
    pub proxy_url: String,     // http://或 socks5h://，留空跟随系统
    #[serde(default)]
    pub proxy_url_runtime_only: bool, // true=代理密码只留内存、落盘剥掉（重启后需重填密码）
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
    pub retry_interval_secs: u64, // 段失败重试基础间隔秒，本地退避=间隔×2^(连续失败-1)（封顶60秒），0=本地立刻重试（Retry-After 下限仍生效）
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
    // ua_speed_test 假开关已删（A13）：智能 UA 自带测速选最快（见
    // ua_speed_test_needed），开关字段只存不读。旧设置文件里的残留值
    // 进 extra 后由 normalize 清掉，serde 默认兼容旧文件。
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
    // ---- 八批合一新增（全部 default，旧设置兼容）----
    #[serde(default)] pub bt_seed_idle_mins: u64, // 无活跃做种停种分钟，0=不限（新装默认60）
    #[serde(default)] pub bt_seed_policy_version: u64, // 做种有界默认策略版本（新装=1，存量=0不静默改）
    #[serde(default)] pub bt_subscription_trackers: String, // 订阅层 tracker（更新只覆盖这一层）
    #[serde(default)] pub bt_user_trackers: String, // 手填层 tracker（永不被订阅更新覆盖）
    #[serde(default)] pub bt_trackers_updated_at: u64,
    #[serde(default)] pub bt_trackers_source: String,
    #[serde(default = "d_max_seeding")] pub max_seeding_tasks: usize, // 同时做种上限，超出排队做种
    #[serde(default)] pub templates: Vec<TaskTemplate>,
    #[serde(default)] pub night_speed_limit_kbps: u64, // 夜间限速，0=关
    #[serde(default)] pub night_start_min: u64, // 分钟 of day
    #[serde(default)] pub night_end_min: u64,
    #[serde(default)] pub tz_offset_mins: i64, // 本地时区偏移（安卓层写入）
    #[serde(default = "d_true")] pub adaptive_shadow: bool, // 自适应调度影子模式：只算不执行
    #[serde(default = "d_true")] pub domain_stats_enabled: bool, // 域名账本（可关可清，不进备份/日志）
    // integrity_patrol_mode 假开关已删（A13）：巡检只有手动端点
    // /api/integrity/patrol，无定时调度消费该字段；残留值 normalize 清。
    #[serde(default)] pub auto_unzip_default: bool,
    #[serde(default)] pub guard_metered_pause: bool, // 计费网络守护（核心判定，安卓执行）
    #[serde(default)] pub guard_seed_on_metered: bool, // 计费网络是否允许做种（默认不允许）
    // ---- v0.2.21 新增 ----
    #[serde(default)] pub mirror_enabled: bool, // 自动镜像总开关，默认关（首次开启界面明示镜像可见链接/IP）
    #[serde(default)] pub mirror_rules: String, // 自定义镜像规则，每行 名称|匹配|模板
    #[serde(default = "d_true")] pub mirror_preset_enabled: bool, // 预置规则（仅总开关开时生效）
    #[serde(default = "d_global_conn")] pub global_conn_limit: usize, // 全局连接总预算 8..=512，默认 96
    #[serde(flatten, default)] pub extra: serde_json::Map<String, serde_json::Value>,
}
fn d_max_seeding() -> usize { 3 }
fn d_global_conn() -> usize { 96 }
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
            proxy_url_runtime_only: false,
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
            ua_host_memory_at: std::collections::HashMap::new(),
            host_conn_caps: std::collections::HashMap::new(),
            threads_auto: true,
            auto_open_on_complete: false,
            auto_install_apk: false,
            bt_seed_idle_mins: 0,
            bt_seed_policy_version: 0,
            bt_subscription_trackers: String::new(),
            bt_user_trackers: String::new(),
            bt_trackers_updated_at: 0,
            bt_trackers_source: String::new(),
            max_seeding_tasks: 3,
            templates: Vec::new(),
            night_speed_limit_kbps: 0,
            night_start_min: 0,
            night_end_min: 0,
            tz_offset_mins: 480,
            adaptive_shadow: true,
            domain_stats_enabled: true,
            auto_unzip_default: false,
            guard_metered_pause: false,
            guard_seed_on_metered: false,
            mirror_enabled: false,
            mirror_rules: String::new(),
            mirror_preset_enabled: true,
            global_conn_limit: 96,
            extra: Default::default(),
        }
    }
}
impl Settings {
    fn normalize(&mut self) {
        // 已删假开关的残留值（旧设置文件/旧界面回写进 extra）清掉，
        // 不让它们在设置文件里无限续命（A13）
        self.extra.remove("ua_speed_test");
        self.extra.remove("integrity_patrol_mode");
        self.threads = self.threads.clamp(1, 128);
        // 限速下限 16KiB/s（非零时）：再小 librqbit 令牌桶会拒单块请求、连接直接结束
        self.speed_limit_kbps = clamp_speed_limit_kbps(self.speed_limit_kbps);
        self.bt_upload_limit_kbps = clamp_speed_limit_kbps(self.bt_upload_limit_kbps);
        if !matches!(self.segment_mode.as_str(), "smart" | "max" | "fixed") {
            self.segment_mode = d_segment_mode();
        }
        self.fixed_segments = self.fixed_segments.clamp(1, 128);
        self.low_battery_percent = if self.low_battery_percent == 0 { 0 } else { self.low_battery_percent.clamp(5, 95) }; // 0=关闭低电量守护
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
        self.global_conn_limit = self.global_conn_limit.clamp(8, 512);
        if self.mirror_rules.len() > 64 * 1024 { self.mirror_rules.truncate(64 * 1024); }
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
        // 自动清理天数钳到 10 年内：存量/导入的超大值乘 86400 会溢出
        self.auto_clean_done_days = self.auto_clean_done_days.min(3650); // u64 下限 0 天然成立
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
        // P1-4：sanitize 后再去重（a/b 与 a_b 撞名只留一个）；恰好一个兜底类
        {
            let mut seen2 = std::collections::HashSet::new();
            self.categories.retain(|c| seen2.insert(c.name.clone()));
            let mut fb_seen = false;
            for c in &mut self.categories {
                if c.is_fallback {
                    if fb_seen { c.is_fallback = false; } else { fb_seen = true; }
                }
            }
            if !fb_seen {
                if let Some(c) = self.categories.iter_mut().find(|c| c.name == "其他") {
                    c.is_fallback = true;
                } else if let Some(c) = self.categories.last_mut() {
                    c.is_fallback = true;
                }
            }
        }
        // P1-26 tracker 三层迁移：旧单字段与预置相同=订阅层，不同=手填层
        if self.bt_subscription_trackers.is_empty() && self.bt_user_trackers.is_empty() {
            if self.bt_trackers.trim() == default_bt_trackers().trim() {
                self.bt_subscription_trackers = self.bt_trackers.clone();
            } else if !self.bt_trackers.trim().is_empty() {
                self.bt_user_trackers = self.bt_trackers.clone();
            }
        }
        self.bt_trackers = effective_trackers(self).join("\n"); // 旧字段镜像有效列表（兼容旧界面）
        self.max_seeding_tasks = self.max_seeding_tasks.clamp(1, 20);
        self.bt_seed_idle_mins = self.bt_seed_idle_mins.min(60 * 24 * 365);
        self.night_speed_limit_kbps = clamp_speed_limit_kbps(self.night_speed_limit_kbps);
        self.night_start_min %= 1440; self.night_end_min %= 1440;
        self.tz_offset_mins = self.tz_offset_mins.clamp(-720, 840);
        self.templates.truncate(64);
        for t in &mut self.templates {
            t.name = t.name.trim().chars().take(40).collect();
            t.speed_limit_kbps = clamp_speed_limit_kbps(t.speed_limit_kbps);
            t.delay_mins = t.delay_mins.min(60 * 24 * 30);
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
            .or_else(|| self.categories.iter().find(|c| c.is_fallback).cloned())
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
    url::Url::parse(&normalize_http_url(url)).ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase().trim_end_matches('.').to_string()))
}
/// 智能 UA 成功后记住站点（持久化进设置，变了才写盘）。
fn remember_ua_success(url: &str, key: &str) {
    if key == "custom" {
        return;
    }
    let Some(host) = host_of(url) else { return };
    let app = app();
    let mut s = app.settings.lock().unwrap_or_else(|e| e.into_inner());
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
    let mut s = app.settings.lock().unwrap_or_else(|e| e.into_inner());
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
fn note_host_conn_cap(url: &str, cap: usize) { note_host_conn_cap_ttl(url, cap, 24 * 3600) }
fn note_host_conn_cap_ttl(url: &str, cap: usize, ttl_secs: u64) {
    let Some(host) = host_of(url) else { return };
    let cap = cap.clamp(1, 128);
    let app = app();
    let mut s = app.settings.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_unix();
    let existing = s.host_conn_caps.get(&host).filter(|c| c.until > now);
    let cur = existing.map(|c| c.cap);
    let new_cap = cur.map(|c| c.min(cap)).unwrap_or(cap);
    // 上限没变且有效期还长就不写盘：429/503 风暴里多条连接同时触发，
    // 旧版每次都整份设置 fsync 落盘（还占着设置锁），纯属自己打自己。
    if cur == Some(new_cap) && existing.map(|c| c.until > now + ttl_secs / 2).unwrap_or(false) {
        return;
    }
    s.host_conn_caps.insert(host, HostConnCap { cap: new_cap, until: now + ttl_secs });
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
        let mut g = self.since.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(now);
        }
    }
    fn stop_at(&self, now: Instant) {
        let mut g = self.since.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = g.take() {
            self.accumulated_ms.fetch_add(now.saturating_duration_since(t).as_millis() as u64, Ordering::SeqCst);
        }
    }
    fn elapsed_ms_at(&self, now: Instant) -> u64 {
        let base = self.accumulated_ms.load(Ordering::SeqCst);
        match *self.since.lock().unwrap_or_else(|e| e.into_inner()) {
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

/// 文件名字节预算：sanitize 本体 <=210 字节，候选名（加区分后缀后）
/// <=222 字节。文件系统单名上限 255 字节，还要给 sidecar 后缀
/// （.liubai.<id>.json 最坏约 33 字节）留位置；旧版按 180 字符截，
/// 中文名 540 字节超限、建 .part 失败还把扩展名切掉。
const FILENAME_BUDGET: usize = 210;
const CANDIDATE_BUDGET: usize = 222;
/// 拆出要保住的扩展名（含点）：.tar.gz 等复合扩展名整段保；
/// 扩展名太长（>32 字节）多半不是真扩展名，不保。
fn filename_ext(name: &str) -> &str {
    let lower = name.to_lowercase();
    for compound in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tar.lz4"] {
        if lower.ends_with(compound) && name.len() > compound.len() {
            return &name[name.len() - compound.len()..];
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 32 => &name[i..],
        _ => "",
    }
}
/// 按字节预算截文件名：保扩展名、按字符边界截主干、不切碎 UTF-8。
fn truncate_filename_bytes(name: &str, budget: usize) -> String {
    if name.len() <= budget {
        return name.to_string();
    }
    let ext = filename_ext(name);
    let stem = &name[..name.len() - ext.len()];
    let stem_budget = budget.saturating_sub(ext.len());
    let mut cut = stem_budget.min(stem.len());
    while cut > 0 && !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    let stem = stem[..cut].trim_end_matches(['.', ' ']);
    if stem.is_empty() {
        // 主干被截空（扩展名占满预算）：退回整体按预算截
        let mut cut = budget.min(name.len());
        while cut > 0 && !name.is_char_boundary(cut) {
            cut -= 1;
        }
        return name[..cut].trim_end_matches(['.', ' ']).to_string();
    }
    format!("{stem}{ext}")
}
fn sanitize_filename(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) || (c as u32) < 32 { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches('.').to_string();
    if s.is_empty() { s = "download".into(); }
    truncate_filename_bytes(&s, FILENAME_BUDGET)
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
    let filename = truncate_filename_bytes(filename, CANDIDATE_BUDGET);
    let p = dir.join(&filename);
    if !p.exists() && !part_path(&p).exists() {
        return p;
    }
    let ext = filename_ext(&filename).to_string();
    let stem = filename[..filename.len() - ext.len()].to_string();
    // 带后缀的候选名也要守 222 字节预算：主干先截到给后缀留够位置
    let with_suffix = |suffix: &str| -> PathBuf {
        let stem_budget = CANDIDATE_BUDGET.saturating_sub(suffix.len() + ext.len());
        let mut cut = stem_budget.min(stem.len());
        while cut > 0 && !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        dir.join(format!("{}{suffix}{ext}", stem[..cut].trim_end_matches(['.', ' '])))
    };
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
        let p = with_suffix(&format!("-{tag}"));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    if tags.len() >= 2 {
        let p = with_suffix(&format!("-{}", tags.join("-")));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    for i in 1..1000 {
        let p = with_suffix(&format!(" ({i})"));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    dir.join(&filename)
}
/// 文件已存在三档的统一落盘解析：skip 返回已有文件（不下载），
/// overwrite 用原名（完成时覆盖），rename 智能改名避开已有文件。
enum Target {
    Path(PathBuf),
    Skip(PathBuf),
}
fn resolve_target(dir: &Path, filename: &str, url: &str, total: Option<u64>, file_exists: &str) -> Target {
    let filename = &truncate_filename_bytes(filename, CANDIDATE_BUDGET);
    let p = dir.join(filename);
    match file_exists {
        // 同名跳过必须有确切大小证据：总大小未知（None/0）时绝不 skip——
        // 旧版无条件跳过会把 chunked 未知总长的新下载当旧文件丢掉（A1）。
        // 完成流程传的是 part 实际长度（见 skip_compare_total），这里只认
        // 已有文件长度与确切总长相等；有预期哈希时调用方再验哈希。
        "skip" if total.map(|t| t > 0 && std::fs::metadata(&p).map(|m| m.is_file() && m.len() == t).unwrap_or(false)).unwrap_or(false) => Target::Skip(p),
        "overwrite" => Target::Path(p),
        _ => Target::Path(unique_path_for(dir, filename, url, total)),
    }
}
/// 完成时同名 skip 的比对总长：已知总长用总长；未知（chunked 无
/// Content-Length）用刚下完的 part 实际长度与已有文件比，part 读不到
/// 或为 0 就没有证据，返回 None 不许 skip（A1）。
fn skip_compare_total(total: u64, part: &Path) -> Option<u64> {
    if total > 0 {
        return Some(total);
    }
    std::fs::metadata(part).ok().map(|m| m.len()).filter(|&n| n > 0)
}

/// 记住最近一次实际落盘目录（follow_last_dir 的依据），变了才写盘。
fn remember_last_save_dir(dir: &Path) {
    let app = app();
    let mut s = app.settings.lock().unwrap_or_else(|e| e.into_inner());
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
// ---------- 目标预订表（P1-16）：同名并发/skip 遇预订改名，NFC 近似+casefold 冲突键 ----------
fn target_key(p: &Path) -> String {
    // casefold 近似：小写 + 去组合附加符（NFC/NFD 常见差异），目录部分原样小写
    let s = p.to_string_lossy().to_lowercase();
    s.chars().filter(|c| !('\u{0300}'..='\u{036f}').contains(c)).collect()
}
fn target_reservations() -> &'static Mutex<std::collections::HashMap<String, u64>> {
    static M: OnceLock<Mutex<std::collections::HashMap<String, u64>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}
fn reserve_target(task_id: u64, path: &Path) -> bool {
    let mut m = target_reservations().lock().unwrap_or_else(|e| e.into_inner());
    match m.get(&target_key(path)) {
        Some(&owner) if owner != task_id => false,
        _ => { m.insert(target_key(path), task_id); true }
    }
}
fn release_target(task_id: u64) {
    target_reservations().lock().unwrap_or_else(|e| e.into_inner())
        .retain(|_, owner| *owner != task_id);
}
fn target_reserved_by_other(task_id: u64, path: &Path) -> bool {
    target_reservations().lock().unwrap_or_else(|e| e.into_inner())
        .get(&target_key(path)).map(|o| *o != task_id).unwrap_or(false)
}
// ---------- 空间（P1-6）：statvfs 按卷投影四级 ----------
#[cfg(unix)]
fn free_space_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) == 0 {
            Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
        } else { None }
    }
}
#[cfg(not(unix))]
fn free_space_bytes(_dir: &Path) -> Option<u64> { None }
#[derive(Clone, Copy, PartialEq, Debug)]
enum SpaceLevel { Ok, Warn, Critical, Blocked }
fn space_level(free: u64, remaining: u64) -> SpaceLevel {
    if remaining > 0 && free < remaining { return SpaceLevel::Blocked; }
    if free < 100 * 1024 * 1024 { return SpaceLevel::Critical; }
    if remaining > 0 && free < remaining.saturating_mul(2) { return SpaceLevel::Warn; }
    if free < 1024 * 1024 * 1024 { return SpaceLevel::Warn; }
    SpaceLevel::Ok
}
fn errno_message(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(28) => "磁盘空间不够了（ENOSPC），清出空间后点继续。".into(),
        Some(13) | Some(1) => "没权限写这个目录（EACCES），换个保存目录再试。".into(),
        Some(30) => "这个目录是只读的（EROFS），换个保存目录再试。".into(),
        Some(36) => "文件名太长，系统不让建。改短一点再试。".into(),
        _ => format!("写文件失败：{e}"),
    }
}
/// 卷标识：unix 用 statvfs f_fsid，同卷任务盘满时一并暂停；
/// 拿不到时回落目录 canonical 路径（判错只是多停/少停，不坏账本）。
fn volume_key(dir: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) {
            unsafe {
                let mut st: libc::statvfs = std::mem::zeroed();
                if libc::statvfs(c.as_ptr(), &mut st) == 0 {
                    return format!("fsid:{}", st.f_fsid as u64);
                }
            }
        }
    }
    format!("dir:{}", dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()).display())
}
/// 盘满处置：本任务进暂停（paused_by=enospc、error_code=enospc），
/// 同卷其他下载中任务一并暂停——它们迟早撞同一堵墙，继续写只会
/// 各自把账本写花。清出空间后用户点继续逐个恢复。
fn handle_enospc(task: &Arc<HttpTask>) {
    let msg = "磁盘空间不够了（ENOSPC），已暂停。清出空间后点继续。".to_string();
    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
    *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "enospc".into();
    *task.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = "enospc".into();
    task.paused.store(true, Ordering::SeqCst);
    let my_dir = task.path.lock().unwrap_or_else(|e| e.into_inner()).clone()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    if let Some(dir) = my_dir {
        let key = volume_key(&dir);
        let others: Vec<Arc<HttpTask>> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter()
            .filter_map(|e| match &e.kind {
                TaskKind::Http(t) if t.id != task.id
                    && matches!(*t.state.lock().unwrap_or_else(|e| e.into_inner()),
                        TaskState::Downloading | TaskState::Probing) => Some(t.clone()),
                _ => None,
            }).collect();
        for t in others {
            let same = t.path.lock().unwrap_or_else(|e| e.into_inner()).clone()
                .and_then(|p| p.parent().map(|d| volume_key(d)))
                .map(|k| k == key).unwrap_or(false);
            if same {
                *t.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
                *t.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "enospc".into();
                *t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = "enospc".into();
                t.paused.store(true, Ordering::SeqCst);
            }
        }
    }
    eprintln!("[BlankDown] 任务 {} 磁盘满，已暂停同卷任务", task.id);
    save_tasks();
}
/// 事前空间检查：已知总长时剩余字节 > 卷可用空间就暂停等清空间，
/// 不开下到一半才爆。返回 true 表示已暂停、调用方停手。
fn enospc_precheck(task: &Arc<HttpTask>, total: u64, downloaded: u64, part: &Path) -> bool {
    if total == 0 || downloaded >= total {
        return false;
    }
    let remaining = total - downloaded;
    let Some(dir) = part.parent() else { return false };
    let Some(free) = free_space_bytes(dir) else { return false };
    if space_level(free, remaining) != SpaceLevel::Blocked {
        return false;
    }
    let short = remaining - free;
    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
        "磁盘空间不够：还差约 {} MB，清出空间后点继续。已暂停，没有继续下载。",
        short.div_ceil(1024 * 1024)));
    *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "enospc".into();
    *task.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = "enospc".into();
    task.paused.store(true, Ordering::SeqCst);
    save_tasks();
    true
}
fn actual_disk_bytes(path: &Path) -> u64 {
    // 实际占盘（稀疏文件按块数），非 unix 回落逻辑大小
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = std::fs::metadata(path) { return m.blocks().saturating_mul(512); }
    }
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}
/// 跨卷交付临时名：pid+任务 id+纳秒+进程内计数，两个任务同秒交付
/// 也不会共用同一临时文件互相截断（A2；旧版只有 pid+秒级时间戳）。
fn deliver_tmp_name(task_id: u64) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos()).unwrap_or(0);
    format!(".liubai-deliver-{}-{task_id}-{nanos}-{n}", std::process::id())
}
/// 跨卷交付拷贝：拷到目标目录临时名→fsync→rename 就位，最后才删源（P0-23）。
fn copy_deliver(task_id: u64, part: &Path, candidate: &Path, overwrite: bool) -> Result<PathBuf, String> {
    let dir = candidate.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    std::fs::create_dir_all(&dir).map_err(|e| errno_message(&e))?;
    // 事前空间查：目标卷可用 < 文件大小直接报，不拷一半才失败
    let size = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if let Some(free) = free_space_bytes(&dir) {
        if free < size {
            return Err(format!("目标磁盘空间不够：还差 {} 字节，清出空间后点继续。", size - free));
        }
    }
    // create_new 独占建临时文件：撞名换一个名字重试，绝不截断别人的
    let (tmp, mut dst) = {
        let mut found = None;
        for _ in 0..100 {
            let t = dir.join(deliver_tmp_name(task_id));
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&t) {
                Ok(f) => { found = Some((t, f)); break; }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(errno_message(&e)),
            }
        }
        found.ok_or_else(|| "交付临时文件建不出来（同名太多），稍后点继续重试。".to_string())?
    };
    {
        let mut src = std::fs::File::open(part)
            .map_err(|e| { let _ = std::fs::remove_file(&tmp); errno_message(&e) })?;
        std::io::copy(&mut src, &mut dst)
            .map_err(|e| { let _ = std::fs::remove_file(&tmp); errno_message(&e) })?;
        dst.sync_all()
            .map_err(|e| { let _ = std::fs::remove_file(&tmp); errno_message(&e) })?;
    }
    drop(dst);
    if candidate.exists() && !overwrite {
        let _ = std::fs::remove_file(&tmp);
        return Err("目标已存在".into());
    }
    if !overwrite {
        // hard_link 原子占位：校验与就位之间别人建了同名文件也不会被覆盖
        match std::fs::hard_link(&tmp, candidate) {
            Ok(()) => { let _ = std::fs::remove_file(&tmp); }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&tmp);
                return Err("目标已存在".into());
            }
            Err(_) => {
                // hard_link 不可用（部分外置存储）：rename 前再校验一次
                if candidate.exists() {
                    let _ = std::fs::remove_file(&tmp);
                    return Err("目标已存在".into());
                }
                std::fs::rename(&tmp, candidate)
                    .map_err(|e| { let _ = std::fs::remove_file(&tmp); errno_message(&e) })?;
            }
        }
    } else {
        // overwrite：新文件已在临时名就位，最后一步才替换旧文件，失败旧文件还在
        match std::fs::rename(&tmp, candidate) {
            Ok(()) => {}
            Err(_) if candidate.exists() => {
                std::fs::remove_file(candidate)
                    .map_err(|e| { let _ = std::fs::remove_file(&tmp); errno_message(&e) })?;
                std::fs::rename(&tmp, candidate).map_err(|e| errno_message(&e))?;
            }
            Err(e) => { let _ = std::fs::remove_file(&tmp); return Err(errno_message(&e)); }
        }
    }
    if let Ok(d) = std::fs::File::open(&dir) { let _ = d.sync_all(); }
    let _ = std::fs::remove_file(part);
    Ok(candidate.to_path_buf())
}
/// 完成改名：rename 策略绝不覆盖已有文件（hard_link 原子占位，撞名自动换唯一名）；
/// overwrite 才先删后改。返回最终落盘路径。
fn finalize_part(task_id: u64, part: &Path, desired: &Path, url: &str, total: Option<u64>, file_exists: &str) -> Result<PathBuf, String> {
    if file_exists == "overwrite" {
        // 新文件先就位再替换：同卷 rename 原子替换；跨卷走 copy_deliver
        match std::fs::rename(part, desired) {
            Ok(()) => return Ok(desired.to_path_buf()),
            Err(e) if e.raw_os_error() == Some(18) => return copy_deliver(task_id, part, desired, true),
            Err(_) if desired.exists() => {
                // Windows 等 rename 不覆盖：先把新文件挪到临时名就位，再换
                return copy_deliver(task_id, part, desired, true);
            }
            Err(e) => return Err(errno_message(&e)),
        }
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
            }
            Err(_) => {
                if candidate.exists() {
                    candidate = unique_path_for(&dir, &name, url, total);
                    continue;
                }
                match std::fs::rename(part, &candidate) {
                    Ok(()) => return Ok(candidate),
                    Err(e) if e.raw_os_error() == Some(18) => {
                        return copy_deliver(task_id, part, &candidate, false);
                    }
                    Err(e) => return Err(errno_message(&e)),
                }
            }
        }
    }
    Err("同名文件太多，改名失败".into())
}

// ---------- 任务模型 ----------
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Probing,
    Downloading,
    Queued,
    #[default]
    Paused,
    Done,
    Error,
    Scheduled, // 定时下载：等 scheduled_at 到点自动开始（不走表、不占并发）
    #[serde(other)]
    Unknown, // 未来版本状态：降级暂停展示，不丢任务（P0-9）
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
            TaskState::Unknown => "paused",
        }
    }
}

pub struct Segment {
    start: u64,
    end: AtomicU64,   // exclusive，可被 work-stealing 缩小
    done: AtomicU64,  // 本段已下字节
    active: AtomicBool,
    rate_bps: AtomicU64, // 本段近 10 秒窗口均速（字节/秒），慢连接剔除/救援判断用
    ewma_bps: AtomicU64, // 窗口均速的指数加权（α=0.3）：慢滴相对判定/拆段比例用，抗抖动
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
            ewma_bps: AtomicU64::new(0),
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
        *self.last_bytes_at.lock().unwrap_or_else(|e| e.into_inner()) = now;
        {
            let mut hist = self.rate_history.lock().unwrap_or_else(|e| e.into_inner());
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
            let old = self.ewma_bps.load(Ordering::SeqCst);
            self.ewma_bps.store(ewma_update(old, rate), Ordering::SeqCst);
        }
        let mut sample = self.rate_sample.lock().unwrap_or_else(|e| e.into_inner());
        *sample = (now, done);
    }
    /// 新连接接手本段时重置测速窗口：剔除判据只看这条连接自己的表现。
    fn reset_rate_window(&self) {
        let done = self.done.load(Ordering::SeqCst);
        *self.rate_history.lock().unwrap_or_else(|e| e.into_inner()) =
            std::collections::VecDeque::from([(Instant::now(), done)]);
        self.rate_bps.store(0, Ordering::SeqCst);
        self.ewma_bps.store(0, Ordering::SeqCst);
        *self.rate_sample.lock().unwrap_or_else(|e| e.into_inner()) = (Instant::now(), done);
        // 还没真收到数据前不算「在收数据」，403 限连接判据才不会误判
        *self.last_bytes_at.lock().unwrap_or_else(|e| e.into_inner()) =
            Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
    }
    /// 近 10 秒窗口均速与实际观察时长（秒）。观察太短时速率不可靠，调用方按时长把关。
    /// 以当前时刻和当前 done 计算，连接停滞时均速会自然衰减。
    fn window_rate(&self) -> (u64, f64) {
        let now = Instant::now();
        let mut hist = self.rate_history.lock().unwrap_or_else(|e| e.into_inner());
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
/// EWMA 更新（α=0.3）：首个样本直接采用，之后平滑；样本 0 不拉低
/// （停滞由空闲超时管，EWMA 只表征「在收数据时的速度」）。
fn ewma_update(old: u64, sample: u64) -> u64 {
    if sample == 0 { return old; }
    if old == 0 { return sample; }
    ((old as f64 * 0.7) + (sample as f64 * 0.3)) as u64
}
/// 慢滴相对判定（B3）：EWMA 持续低于同任务活跃段 EWMA 中位数的 1/5、
/// 观察满 8 秒（过慢启动）、剩余还够拖 10 秒以上 = 被单连接限速。
/// 只做相对判定不设绝对阈值：弱网/用户限速下全员都慢时中位数同样低，
/// 不会把所有连接一起砍掉。处置与慢连接剔除相同（还段换连接，已下不丢）。
/// 假死剔除（v0.2.20）：本连接长时间零数据、但同任务其他连接还在收
/// （中位数>0）= 这条连接假死，还段换连接，不等 10 秒空闲超时整段重试。
/// 全员零数据（断网/魔法线路全塌）不剔——剔了换新连接也一样，靠空闲
/// 超时+退避。观察满 6 秒防启动抖动，同段最多剔 2 次。
fn should_evict_stalled(rate: u64, median: u64, remaining: u64,
                        secs_since_data: f64, evict_count: usize) -> bool {
    rate == 0 && median > 0
        && remaining >= 512 * 1024
        && secs_since_data >= 6.0
        && evict_count < 2
}
fn should_slow_drip(ewma: u64, median_ewma: u64, remaining: u64,
                    observed_secs: f64, evict_count: usize) -> bool {
    ewma > 0 && median_ewma > 0
        && (ewma as f64) < median_ewma as f64 * 0.2
        && observed_secs >= 8.0
        && remaining >= 512 * 1024
        && remaining as f64 / ewma as f64 > 10.0
        && evict_count < 2
}
/// EWMA 比例拆段点（B3）：慢段救援/偷段时不一律对半——原段保留与其
/// 速度成比例的一份、新段拿走与中位速度成比例的一份，两边预计同时
/// 下完，治对半拆完慢段仍拖尾。比例钳在 25%–75% 防切出碎段；
/// 无速度数据（任一为 0）回退对半。
fn ewma_split_point(pos: u64, cur_end: u64, own_rate: u64, peer_rate: u64) -> u64 {
    if cur_end <= pos { return pos; }
    let remaining = cur_end - pos;
    if own_rate == 0 || peer_rate == 0 {
        return pos + remaining / 2;
    }
    let own_share = own_rate as f64 / (own_rate as f64 + peer_rate as f64);
    let share = own_share.clamp(0.25, 0.75);
    pos + ((remaining as f64 * share) as u64).clamp(1, remaining.saturating_sub(1).max(1))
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
/// 206 校验：Content-Range 起点必须与请求一致、终点不许越过请求终点、
/// 总长与已知总长一致（总长给 * 时已知总长兜底，未知则拒）。
/// 服务器合法钳制/单响应限长回的短区间接受：done 按实际收到推进，
/// 剩余部分下一轮请求再补；Content-Length 给了必须与区间长一致，
/// 没给（chunked）按 Content-Range 区间长边收边数、收满即停。
/// end=u64::MAX 表示开区间请求（bytes=pos-）。
fn validate_range_response(pos: u64, end: u64, known_total: u64,
                           cr: Option<(u64, u64, Option<u64>)>,
                           content_length: Option<u64>) -> Result<u64, String> {
    let Some((cr_start, cr_end, cr_total)) = cr else {
        return Err("服务器返回 206 但没有可解析的 Content-Range".into());
    };
    if cr_start != pos {
        return Err(format!("Content-Range 起点 {cr_start} 与请求起点 {pos} 不一致"));
    }
    if cr_end < cr_start {
        return Err(format!("Content-Range 终点 {cr_end} 小于起点 {cr_start}"));
    }
    let total = match cr_total {
        Some(t) => t,
        None if known_total > 0 => known_total,
        None => return Err("Content-Range 没给总长（*），且本地也不知道总长，无法校验文件完整性".into()),
    };
    if total == 0 || cr_end >= total {
        return Err(format!("Content-Range 终点 {cr_end} 超出总长 {total}"));
    }
    if known_total > 0 && total != known_total {
        return Err(format!("Content-Range 总长 {total} 与已知总长 {known_total} 不一致，文件可能已变化"));
    }
    let want_end = if end == u64::MAX { total - 1 } else { end - 1 };
    if cr_end > want_end {
        return Err(format!("Content-Range 终点 {cr_end} 超过请求终点 {want_end}"));
    }
    match content_length {
        Some(cl) if cl == cr_end - cr_start + 1 => Ok(total),
        Some(cl) => Err(format!("Content-Length {cl} 与 Content-Range 长度 {} 不一致", cr_end - cr_start + 1)),
        None => Ok(total),
    }
}
/// 解析 416 的 Content-Range: bytes */N（N=服务器当前总长；* 返回 None）。
fn parse_416_total(v: &str) -> Option<u64> {
    let v = v.trim().strip_prefix("bytes")?.trim();
    let total = v.strip_prefix("*/")?.trim();
    if total == "*" { None } else { total.parse().ok() }
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Range416 {
    Complete,            // pos == 服务器总长（含空文件 pos=0,N=0）：本段下满
    FileChanged(u64),    // N < pos：文件变短/换版，整份重下（带新总长）
    Contradiction(u64),  // N > pos 却回 416：服务器自相矛盾，钳到 N 重试一次
    Unknown,             // 没给 */N：靠已知总长判，判不了走重试不判永久失败
}
fn classify_416(pos: u64, server_total: Option<u64>) -> Range416 {
    match server_total {
        Some(n) if pos == n => Range416::Complete,
        Some(n) if pos > n => Range416::FileChanged(n),
        Some(n) => Range416::Contradiction(n),
        None => Range416::Unknown,
    }
}
/// HTTP 校验器（RFC 9110）：强 ETag 优先，没有强 ETag 用 Last-Modified 日期退路；
/// 弱 ETag（W/ 开头）规范明说不能用于 If-Range，绝不采用。
#[derive(Clone, PartialEq, Debug)]
pub struct Validator {
    pub value: String, // If-Range 原文（强 ETag 含引号 / HTTP 日期原文）
    pub is_etag: bool,
}
/// 强 ETag 形态校验：单个带引号的不透明串（RFC 9110 entity-tag）。
/// 弱标签 W/、多标签列表、*、无引号裸串都不许进 If-Range——发错形态
/// 服务器要么忽略要么误判，拼出坏文件还不自知。不剥 W/ 伪造强标签。
fn is_strong_etag(v: &str) -> bool {
    let v = v.trim();
    v.len() >= 2 && v.starts_with('"') && v.ends_with('"')
        && !v[1..v.len() - 1].contains('"')
        && !v.chars().any(|c| c.is_control())
}
fn validator_from_headers(etag: Option<&str>, last_modified: Option<&str>) -> Option<Validator> {
    if let Some(e) = etag.map(|v| v.trim()).filter(|v| !v.is_empty()) {
        if is_strong_etag(e) {
            return Some(Validator { value: e.to_string(), is_etag: true });
        }
        // 弱/畸形 ETag 不用 If-Range，落到日期退路
    }
    // 日期退路只认能解析的 HTTP-date 原文（If-Range 日期形须与
    // Last-Modified 精确相等比较，垃圾串发过去只会误判换版整份重下）
    last_modified.map(|v| v.trim()).filter(|v| !v.is_empty() && parse_http_date(v).is_some())
        .map(|v| Validator { value: v.to_string(), is_etag: false })
}
/// Content-Length 三方对账（B2）：探测总长 / 本次响应总长 / 已下字节。
/// 已有字节时总长变了 = 换版（绝不拼）；还没字节时以本次 GET 响应为准
/// 更新总长（HEAD 探测撒谎不该打死任务）；响应没给总长维持已知。
#[derive(Clone, Copy, PartialEq, Debug)]
enum LengthReconcile { Keep, UpdateTotal(u64), FileChanged(u64) }
fn reconcile_total(known_total: u64, response_total: Option<u64>,
                   downloaded: u64) -> LengthReconcile {
    match response_total {
        None => LengthReconcile::Keep,
        Some(n) if known_total == 0 => {
            if n > 0 { LengthReconcile::UpdateTotal(n) } else { LengthReconcile::Keep }
        }
        Some(n) if n == known_total => LengthReconcile::Keep,
        Some(n) if downloaded == 0 => LengthReconcile::UpdateTotal(n),
        Some(n) => LengthReconcile::FileChanged(n),
    }
}
/// 实际收到 vs 声明长度对账：少了 = 提前 EOF 可续传重试；多了只取声明内
/// （调用方按 expected_len 截断写盘并断开，不把多余字节当文件内容）。
#[derive(Clone, Copy, PartialEq, Debug)]
enum ActualLength { Exact, Short, Over, Unknown }
fn reconcile_actual(declared: Option<u64>, actual: u64) -> ActualLength {
    match declared {
        None => ActualLength::Unknown,
        Some(d) if actual < d => ActualLength::Short,
        Some(d) if actual > d => ActualLength::Over,
        Some(_) => ActualLength::Exact,
    }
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

/// 任务共用元数据（八批合一）：uuid/时间/备注标签/期望名/暂停来源/错误码等。
pub struct TaskMeta {
    uuid: String,
    created_at: u64,
    terminal_at: AtomicU64,
    note: Mutex<String>,
    tags: Mutex<Vec<String>>,
    desired_name: Mutex<Option<String>>,
    desired_dir: Mutex<Option<String>>,
    paused_by: Mutex<String>, // ""/manual/guard_metered/guard_battery/guard_schedule/seed_policy/system
    error_code: Mutex<String>,
    incognito: bool,
    auto_unzip: bool,
    unzip_state: Mutex<String>,
    extra: Mutex<serde_json::Map<String, serde_json::Value>>,
    boost_until: AtomicU64,
    rev: AtomicU64,
}
impl TaskMeta {
    fn new(uuid: String, created_at: u64) -> Self {
        TaskMeta { uuid: if uuid.is_empty() { new_uuid() } else { uuid },
            created_at: if created_at == 0 { now_unix() } else { created_at },
            terminal_at: AtomicU64::new(0), note: Mutex::new(String::new()),
            tags: Mutex::new(Vec::new()), desired_name: Mutex::new(None),
            desired_dir: Mutex::new(None), paused_by: Mutex::new(String::new()),
            error_code: Mutex::new(String::new()), incognito: false, auto_unzip: false,
            unzip_state: Mutex::new(String::new()), extra: Mutex::new(Default::default()),
            boost_until: AtomicU64::new(0), rev: AtomicU64::new(0) }
    }
}
pub struct HttpTask {
    id: u64,
    url: String,
    headers: Vec<(String, String)>, // Cookie/Referer 等（外部传入时带入）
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
    conn_cap: AtomicUsize, // 429/503/403限连接后本任务并发上限，0=不限（域名上限另存设置）
    conn_cap_at: AtomicU64, // 上限最近一次被压低的 unix 秒，调度据此每 10 秒试探恢复
    cap_source: Mutex<String>, // conn_cap 来源：none/host_memory/http_403/http_429/http_503/sequential（日志判读）
    http_403_count: AtomicUsize, // 本任务累计撞 403 次数（日志判读，下发 task_json）
    http_429_count: AtomicUsize,
    http_503_count: AtomicUsize,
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
    meta: TaskMeta,
    retry_after_until: AtomicU64, // Retry-After 挂起自动继续时刻，0=无
    retry_after_manual: AtomicBool, // >3600 挂起等手动，点继续可提前试
    link_expires_at: AtomicU64,
    hash_source: Mutex<String>, // user/repr_digest/github_digest/manual/auto
    fingerprint_size: AtomicU64,
    fingerprint_mtime: AtomicU64,
    integrity_status: Mutex<String>, // ok/missing/changed/unverified
    delivery_state: Mutex<String>, // journal: ""/prepared/copied/delivered
    delivery_final: Mutex<Option<String>>,
    backup_urls: Mutex<Vec<String>>,
    speed_ema: Mutex<(Instant, u64, f64)>, // 核心采样（与轮询解耦）
    host_gate_wait_ms: AtomicU64,
    // v0.2.21：镜像实际下载地址（原 url 不变作身份/去重），mirror_used 为空=走原链接
    active_url: Mutex<String>,
    mirror_used: Mutex<String>,
    mirror_tried: Mutex<Vec<String>>,
    hash_progress: AtomicU64, // 完整性检查已算字节（边下边算水位线/文件重读进度）
    stream_hasher: Mutex<Option<hash_stream::StreamHasher>>,
    stream_hash_failed: AtomicBool, // 流式哈希放弃（pending 超限等），回退下完算
}
impl HttpTask {
    fn active_url(&self) -> String {
        let a = self.active_url.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if a.is_empty() { self.url.clone() } else { a }
    }
    fn headers_for_active(&self) -> Vec<(String, String)> {
        // 镜像是第三方主机：凭据头绝不带过去（Cookie/Authorization 等）
        let active = self.active_url();
        if host_of(&active) == host_of(&self.url) {
            self.headers.clone()
        } else {
            self.headers.iter().filter(|(k, _)| !is_sensitive_header(k)).cloned().collect()
        }
    }
    fn part_file(&self, path: &Path) -> PathBuf {
        self.part_override.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| part_path_for(path, self.id))
    }
    fn sidecar_file(&self, path: &Path) -> PathBuf {
        self.sidecar_override.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| sidecar_path_for(path, self.id))
    }
    fn clear_error(&self) {
        // 已判失败时不许清红字：其他段迟到完成/进度不能把失败原因抹掉
        if !self.failed.load(Ordering::SeqCst) {
            *self.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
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
    save_dir: Mutex<Option<String>>, // 首次入引擎后钉死为实际落盘目录，改设置不影响老任务
    save_dir_pinned: AtomicBool, // save_dir 已是钉死的实际目录（区别于建任务时用户指定）
    speed_limit_kbps: AtomicU64, // 单任务限速：入引擎时经 ratelimits 生效，运行时改走暂停→移出→重新入引擎
    scheduled_at: AtomicU64,
    auto_retry_count: AtomicU32,
    next_retry_at: AtomicU64,
    path: Mutex<Option<String>>, // 落盘路径（输出目录/种子名），重启恢复也下发
    category: Mutex<String>,
    meta: TaskMeta,
    generation: AtomicU64, // 入引擎代次：暂停/删除/重入递增，过期回调丢弃（P0-6）
    adding: AtomicBool,
    is_private: AtomicBool,
    in_private_session: AtomicBool, // 句柄实际所在会话（翻转 is_private 后操作句柄以此为准）
    has_webseeds: AtomicBool,
    webseeds: Mutex<Vec<String>>,
    torrent_source: Mutex<String>, // magnet/url/file
    torrent_file: Mutex<Option<String>>, // 私有种子本地副本路径（不进备份/日志）
    uploaded_bytes: AtomicU64, // 累计上传（持久化，重启不清零）
    seed_intent: Mutex<String>, // ""/seeding/stopped_manual/stopped_policy/queued
    seed_active_ms: AtomicU64,
    seed_idle_ms: AtomicU64,
    last_upload_snapshot: AtomicU64,
    last_seed_tick: Mutex<Option<Instant>>,
    probe_started_at: AtomicU64,
    only_files: Mutex<Vec<usize>>,
    task_trackers: Mutex<Vec<String>>,
    task_tracker_tiers: Mutex<Vec<Vec<String>>>,
    file_list: Mutex<Vec<(String, u64)>>,
    upload_limit_kbps: AtomicU64,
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
    torrent_session_private: Mutex<Option<Arc<librqbit::Session>>>, // private 独立会话：关 DHT/空 tracker
    torrent_session_private_init: tokio::sync::Mutex<()>,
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
            torrent_session_private: Mutex::new(None),
            torrent_session_private_init: tokio::sync::Mutex::new(()),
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


// ---------- 地基：隔离/journal/脱敏/错误码（八批合一） ----------
const TASKS_SCHEMA_VERSION: u64 = 1;
const SETTINGS_SCHEMA_VERSION: u64 = 1;
const BACKUP_SCHEMA_VERSION: u64 = 2;
static TASKS_FUTURE_VERSION: AtomicBool = AtomicBool::new(false);
static SETTINGS_FUTURE_VERSION: AtomicBool = AtomicBool::new(false);
fn preserved_unknown_tasks() -> &'static Mutex<Vec<serde_json::Value>> {
    static V: OnceLock<Mutex<Vec<serde_json::Value>>> = OnceLock::new();
    V.get_or_init(|| Mutex::new(Vec::new()))
}
/// 坏文件隔离：复制一份 .bad.<时间> 留证，原文件不动（P0-9）。
fn quarantine_file(path: &Path) -> Option<PathBuf> {
    if !path.exists() { return None; }
    let mut os = path.as_os_str().to_owned();
    os.push(format!(".bad.{}", now_unix()));
    let dst = PathBuf::from(os);
    std::fs::copy(path, &dst).ok().map(|_| dst)
}
fn journal_append(event: &str, task_id: u64, detail: &str) {
    // journal：关键状态跃迁追加一行（脱敏），崩溃后可对账；上限滚动截断
    let path = data_dir().join("liubai-journal.jsonl");
    let line = serde_json::json!({"at": now_unix(), "event": event, "task": task_id,
        "detail": redact_sensitive_text(detail)}).to_string();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
        let _ = f.sync_data();
    }
    if let Ok(m) = std::fs::metadata(&path) {
        if m.len() > 2 * 1024 * 1024 {
            if let Ok(t) = std::fs::read_to_string(&path) {
                let tail: Vec<&str> = t.lines().rev().take(2000).collect();
                let kept: Vec<&str> = tail.into_iter().rev().collect();
                let _ = atomic_write(&path, &kept.join("\n"));
            }
        }
    }
}
/// 文本脱敏：链接 query/userinfo、passkey/token 参数、长 hex 哈希一律抹掉。
fn redact_sensitive_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for token in raw.split_inclusive(|c: char| c.is_whitespace()) {
        let t = token.trim_end();
        let ws = &token[t.len()..];
        if t.contains("://") || t.to_lowercase().starts_with("magnet:") {
            out.push_str(&strip_url_secrets(t).0);
        } else if t.split_once('=').map(|(k, _)| SENSITIVE_PARAMS.contains(&k.to_lowercase().as_str())).unwrap_or(false) {
            out.push_str(&format!("{}=[redacted]", t.split_once('=').unwrap().0));
        } else if t.len() == 20 && t.starts_with('-') && t.as_bytes().get(7) == Some(&b'-') {
            // peer_id 随机尾不进日志（前缀可留，便于认客户端）
            out.push_str(&format!("{}[redacted]", &t[..8]));
        } else if t.len() >= 32 && t.chars().all(|c| c.is_ascii_hexdigit()) {
            out.push_str("[hash]");
        } else {
            out.push_str(t);
        }
        out.push_str(ws);
    }
    out.chars().take(500).collect()
}
const SENSITIVE_PARAMS: &[&str] = &["token","passkey","authkey","auth","key","sig","signature","expires","expire","x-amz-signature","x-amz-credential","x-amz-security-token","access_token","api_key","apikey","password","secret","session","cookie","credential","policy","x-goog-signature","x-goog-credential","peer_id"];
/// 剥链接秘密：userinfo 密码 + 敏感 query 参数。返回 (剥后, 剥掉个数)。
fn strip_url_secrets(url: &str) -> (String, usize) {
    let mut stripped = 0usize;
    let mut u = url.to_string();
    if let Some(se) = u.find("://") {
        let rest = u[se + 3..].to_string();
        let aend = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = rest[..aend].to_string();
        if let Some(at) = authority.rfind('@') {
            let userinfo = &authority[..at];
            if userinfo.contains(':') {
                stripped += 1;
                u = format!("{}://{}@{}", &u[..se], userinfo.split(':').next().unwrap_or(""), &rest[at + 1..]);
            }
        }
    }
    if let Some(q) = u.find('?') {
        let (head, tail) = u.split_at(q + 1);
        let (query, frag) = match tail.find('#') {
            Some(f) => (&tail[..f], &tail[f..]),
            None => (tail, ""),
        };
        let mut kept = Vec::new();
        for pair in query.split('&') {
            if pair.is_empty() { continue; }
            let k = pair.split('=').next().unwrap_or("").to_lowercase();
            let k = percent_decode(&k);
            if SENSITIVE_PARAMS.contains(&k.as_str()) || k.contains("passkey") || k.contains("token") {
                stripped += 1;
            } else {
                kept.push(pair);
            }
        }
        u = if kept.is_empty() { format!("{}{}", head.trim_end_matches('?'), frag) }
            else { format!("{}{}{}", head, kept.join("&"), frag) };
    }
    (u, stripped)
}
fn url_has_secrets(url: &str) -> bool { strip_url_secrets(url).1 > 0 }
/// 签名链接过期时刻解析（P1-50）：expires/expire/X-Amz-Date+Expires 等，0=未知。
fn link_expires_at(url: &str) -> u64 {
    let Some(q) = url.split('?').nth(1) else { return 0 };
    let mut amz_date = 0u64; let mut amz_exp = 0u64;
    for pair in q.split('&') {
        let mut it = pair.splitn(2, '=');
        let k = it.next().unwrap_or("").to_lowercase();
        let v = percent_decode(it.next().unwrap_or(""));
        match k.as_str() {
            "expires" | "expire" | "exp" | "deadline" => {
                if let Ok(n) = v.parse::<u64>() {
                    if n > 1_000_000_000_000 { return n / 1000; }
                    if n > 1_000_000_000 { return n; }
                }
            }
            "x-amz-date" => { amz_date = parse_http_date(&v).unwrap_or(0); }
            "x-amz-expires" => { amz_exp = v.parse().unwrap_or(0); }
            _ => {}
        }
    }
    if amz_date > 0 && amz_exp > 0 { amz_date + amz_exp } else { 0 }
}
/// HTTP-date / ISO8601 基本解析 → unix 秒（Retry-After 日期形、X-Amz-Date 共用）。
fn parse_http_date(s: &str) -> Option<u64> {
    let s = s.trim();
    // ISO8601 20260101T000000Z
    if s.len() == 16 && s.ends_with('Z') && s.as_bytes().get(8) == Some(&b'T') {
        let (y, mo, d) = (s[0..4].parse::<i64>().ok()?, s[4..6].parse::<u64>().ok()?, s[6..8].parse::<u64>().ok()?);
        let (h, mi, sec) = (s[9..11].parse::<u64>().ok()?, s[11..13].parse::<u64>().ok()?, s[13..15].parse::<u64>().ok()?);
        return civil_to_unix(y, mo, d, h, mi, sec);
    }
    // IMF-fixdate: Wed, 21 Oct 2015 07:28:00 GMT
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() >= 5 {
        let d: u64 = parts[1].parse().ok()?;
        let mo = month_num(parts[2])?;
        let y: i64 = parts[3].parse().ok()?;
        let t: Vec<&str> = parts[4].split(':').collect();
        if t.len() == 3 {
            return civil_to_unix(y, mo, d, t[0].parse().ok()?, t[1].parse().ok()?, t[2].parse().ok()?);
        }
    }
    // RFC850 / asctime 粗解析：找月名与时间
    None
}
fn month_num(m: &str) -> Option<u64> {
    ["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"]
        .iter().position(|x| *x == m).map(|i| i as u64 + 1)
}
fn civil_to_unix(y: i64, mo: u64, d: u64, h: u64, mi: u64, sec: u64) -> Option<u64> {
    if !(1..=12).contains(&mo) || d == 0 || d > 31 || h > 23 || mi > 59 || sec > 60 { return None; }
    // days from civil (Howard Hinnant 算法)
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = (y_adj - era * 400) as u64;
    let mp = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe as i64 - 719468;
    if days < 0 { return None; }
    Some(days as u64 * 86400 + h * 3600 + mi * 60 + sec)
}
/// Retry-After 解析：秒数或 HTTP-date（P0-11）。返回等待秒数。
fn parse_retry_after(value: &str, now: u64) -> Option<u64> {
    let v = value.trim();
    if let Ok(n) = v.parse::<u64>() { return Some(n); }
    parse_http_date(v).map(|t| t.saturating_sub(now))
}
/// Retry-After 三档分流（按实际等待秒数判，见 effective_retry_wait_secs）：
/// <=60 本线程可打断睡等；61..=3600 挂起任务、到期自动继续；
/// >3600 挂起等手动（点继续可提前试）。
#[derive(Clone, Copy, PartialEq, Debug)]
enum RetryTier { Sleep, Suspend, Manual }
fn retry_after_tier(secs: u64) -> RetryTier {
    if secs <= 60 { RetryTier::Sleep } else if secs <= 3600 { RetryTier::Suspend } else { RetryTier::Manual }
}
/// 实际重试等待：Retry-After 是下限不是替代——取 max(本地退避, Retry-After)
/// 再按三档分流。服务器给小值（如 1 秒）不能把本地指数退避（封顶 60 秒）
/// 压短抢跑；本地退避也不能短于服务器明说的间隔。无 Retry-After 只看本地。
fn effective_retry_wait_secs(local_secs: u64, retry_after: Option<u64>) -> u64 {
    local_secs.max(retry_after.unwrap_or(0))
}
/// 403 限连接的本地退避是毫秒级，同一规则换算到毫秒：max(本地 ms, RA 秒×1000)。
fn effective_retry_wait_ms(local_ms: u64, retry_after: Option<u64>) -> u64 {
    local_ms.max(retry_after.unwrap_or(0).saturating_mul(1000))
}
/// 状态码分类（P1-8/P1-23 共用）：永久错误不白重试。
#[derive(Clone, Copy, PartialEq, Debug)]
enum HttpErrClass { Permanent, Transient, RateLimited, Auth }
fn classify_http_status(status: u16) -> HttpErrClass {
    match status_disposition(status) {
        StatusDisposition::RateLimited => HttpErrClass::RateLimited,
        StatusDisposition::Auth => HttpErrClass::Auth,
        StatusDisposition::Permanent | StatusDisposition::LegalBlocked
            | StatusDisposition::ProxyAuth => HttpErrClass::Permanent,
        StatusDisposition::RetryNewConnection | StatusDisposition::Transient =>
            HttpErrClass::Transient,
    }
}
/// 状态码处置表（B1，RFC 9110/8470/7725）：时机问题与法律阻断分开，
/// 不一律 4xx 失败、也不一律重试。
/// - 408 服务器等请求超时 / 425 Too Early / 421 连接串话：换新连接重试，
///   不降并发、不记域名上限（不是限流）；
/// - 429/503 限流过载：读 Retry-After 退避 + 并发减半记上限；
/// - 451 法律阻断：不重试、不自动换代理绕，保留已下分片报错换源；
/// - 407 是代理要登录（不是目标站拒绝）：不重试，提示查代理账号；
/// - 未知 4xx 按 400 终止、未知 5xx 按 500 有限重试，防新码死循环。
#[derive(Clone, Copy, PartialEq, Debug)]
enum StatusDisposition {
    RetryNewConnection, // 408/425/421
    RateLimited,        // 429/503
    Transient,          // 500/502/504/未知 5xx
    Auth,               // 401/403（403 另有专路判限连接）
    ProxyAuth,          // 407
    LegalBlocked,       // 451
    Permanent,          // 其余 4xx
}
fn status_disposition(status: u16) -> StatusDisposition {
    match status {
        408 | 421 | 425 => StatusDisposition::RetryNewConnection,
        429 | 503 => StatusDisposition::RateLimited,
        401 | 403 => StatusDisposition::Auth,
        407 => StatusDisposition::ProxyAuth,
        451 => StatusDisposition::LegalBlocked,
        500 | 502 | 504 => StatusDisposition::Transient,
        _ if status >= 500 => StatusDisposition::Transient,
        _ if status >= 400 => StatusDisposition::Permanent,
        _ => StatusDisposition::Transient,
    }
}
/// Proxy-Authenticate 挑战方案（407 时判能不能自动应答）：只认 Basic，
/// NTLM/Negotiate/Digest 明确报不支持，不假装重试刷认证。
fn proxy_auth_schemes(headers: &ureq::http::HeaderMap) -> Vec<String> {
    let mut out = Vec::new();
    for v in headers.get_all("proxy-authenticate") {
        if let Ok(v) = v.to_str() {
            for part in v.split(',') {
                if let Some(scheme) = part.trim().split_whitespace().next() {
                    let scheme = scheme.to_ascii_lowercase();
                    if !scheme.is_empty() && !out.contains(&scheme) {
                        out.push(scheme);
                    }
                }
            }
        }
    }
    out
}
fn http_status_message(status: u16) -> String {
    match status {
        400 => "请求被服务器拒绝（400），链接可能不完整。".into(),
        401 => "需要登录（401），先在浏览器登录再复制链接添加。".into(),
        403 => "服务器拒绝访问（403），可能需要登录或链接已过期。可以先在浏览器里登录，再复制链接手动添加。".into(),
        404 => "文件不存在（404），链接可能已失效。".into(),
        405 => "服务器不允许这种下载方式（405）。".into(),
        410 => "文件已被删除（410），链接失效。".into(),
        407 => "代理要求认证（407），这是代理在要登录、不是目标站拒绝。检查设置里的代理用户名密码。".into(),
        408 => "服务器等请求超时（408），已换新连接自动重试。".into(),
        416 => "续传位置对不上（416），文件可能已换版。".into(),
        421 => "连接被服务器指错了方向（421），已换新连接自动重试。".into(),
        425 => "服务器说请求太早（425），已稍等自动重试。".into(),
        429 => "请求太频繁被限流（429），已自动放慢稍后继续。".into(),
        451 => "因法律原因不可用（451），已停止且不会自动重试。已下载的部分保留着，换个链接或来源再试。".into(),
        500..=599 => format!("服务器出错（{status}），稍后自动重试。"),
        _ => format!("服务器返回 {status}，链接可能已失效或需要登录。"),
    }
}
fn error_code_for_status(status: u16) -> &'static str {
    match status { 401 => "http_401", 403 => "http_403", 404 => "http_404", 407 => "http_407",
        408 => "http_408", 410 => "http_410", 416 => "http_416", 425 => "http_425",
        429 => "http_429", 451 => "http_451", 503 => "http_503", _ => "http_other" }
}
fn install_panic_hook() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let loc = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
            let path = data_dir().join("liubai-panic.log");
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                let _ = writeln!(f, "{} {} {}", now_unix(), loc, redact_sensitive_text(&msg));
            }
            prev(info);
        }));
    });
}
/// 段账本校验/修复（P0-9/P1-18 共用）：done 钳段长、越界钳 total、重叠判坏。
fn sanitize_segments(total: u64, segs: &[(u64, u64, u64)]) -> Option<Vec<(u64, u64, u64)>> {
    let mut v: Vec<(u64, u64, u64)> = Vec::new();
    for &(start, end, done) in segs {
        if end <= start { continue; }
        let end = if total > 0 { end.min(total) } else { end };
        if end <= start { continue; }
        v.push((start, end, done.min(end - start)));
    }
    v.sort_by_key(|x| x.0);
    for w in v.windows(2) {
        if w[1].0 < w[0].1 { return None; } // 重叠账本不可信
    }
    Some(v)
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
        // parse_with_bak/load_json_with_bak 会回落 .bak，恢复语义不变。
        // 例外（v0.2.20 批A）：旧主文件已损坏（.json 解析不了）时绝不拿它
        // 覆盖 .bak——从 .bak 恢复后首次保存正是这个场景，覆盖掉唯一好
        // 备份、崩溃窗口内整表丢失。坏主文件改名隔离留证，.bak 原样保留。
        let old_corrupt = path.extension().map(|e| e == "json").unwrap_or(false)
            && std::fs::read_to_string(path)
                .map(|t| !t.trim().is_empty()
                    && serde_json::from_str::<serde_json::Value>(&t).is_err())
                .unwrap_or(false);
        if old_corrupt {
            quarantine_file(path);
        } else {
            let mut bak_os = path.as_os_str().to_owned();
            bak_os.push(".bak");
            let _ = std::fs::rename(path, PathBuf::from(bak_os));
        }
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => {
            if let Some(parent) = path.parent() {
                if let Ok(d) = std::fs::File::open(parent) { let _ = d.sync_all(); }
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}
/// 解析 JSON 文件，主文件缺失/损坏/形状不对时回落 .bak 再解析。
/// 不能只判主文件非空就用：sidecar 主文件损坏但非空时旧版直接拿坏文本
/// 解析失败、永不回落 .bak，断点账本整份丢弃。主、备都解析不了返回 None。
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
/// 主 JSON 加载结果（A3）：任务/设置主文件损坏时先试 .bak 恢复，
/// .bak 也坏才隔离+空表。旧版只读主文件，解析失败直接隔离返回
/// 空/默认，原子写留的 .bak 在最需要时用不上，任务表整表消失。
enum JsonLoad {
    Main(serde_json::Value),
    /// 主文件缺失/为空/损坏，已从 .bak 恢复（调用方隔离坏主文件+提示）
    Bak(serde_json::Value),
    /// 主文件与 .bak 都解析不了（调用方隔离后用空/默认）
    Corrupt,
    /// 主文件与 .bak 都不存在（新装）
    Missing,
}
fn load_json_with_bak(path: &Path) -> JsonLoad {
    let mut bak_os = path.as_os_str().to_owned();
    bak_os.push(".bak");
    let bak = PathBuf::from(bak_os);
    let main_text = std::fs::read_to_string(path).ok().filter(|t| !t.trim().is_empty());
    if let Some(t) = &main_text {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
            return JsonLoad::Main(v);
        }
    }
    let bak_text = std::fs::read_to_string(&bak).ok().filter(|t| !t.trim().is_empty());
    if let Some(t) = &bak_text {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
            return JsonLoad::Bak(v);
        }
    }
    if main_text.is_some() || bak_text.is_some() || path.exists() || bak.exists() {
        JsonLoad::Corrupt
    } else {
        JsonLoad::Missing
    }
}
/// .bak 恢复/双坏隔离的统一收尾：坏主文件隔离留证（不删），记 journal。
fn note_json_recovery(path: &Path, what: &str, from_bak: bool) {
    if path.exists() {
        quarantine_file(path);
    }
    if from_bak {
        eprintln!("[BlankDown] {what}主文件损坏，已从备份恢复。");
        journal_append("bak_recovered", 0, what);
    } else {
        eprintln!("[BlankDown] {what}主文件与备份都损坏，已隔离，用空/默认启动。");
        journal_append("json_corrupt", 0, what);
    }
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
    let mut set = app.clipboard_dismissed.lock().unwrap_or_else(|e| e.into_inner());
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
// 请求带 header X-BlankDown-Token。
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
fn settings_from_value(v: &serde_json::Value) -> Settings {
    // 逐字段容错：坏字段回默认、好字段保留、未知字段进 extra（P0-9）
    let obj = match v.get("settings") { Some(inner) if v.get("schema_version").is_some() => inner, _ => v };
    if let Ok(s) = serde_json::from_value::<Settings>(obj.clone()) { return s; }
    let mut base = serde_json::to_value(Settings::default()).unwrap_or_default();
    if let (Some(base_obj), Some(src)) = (base.as_object_mut(), obj.as_object()) {
        for (k, val) in src {
            let old = base_obj.insert(k.clone(), val.clone());
            if serde_json::from_value::<Settings>(serde_json::Value::Object(base_obj.clone())).is_err() {
                match old { Some(o) => { base_obj.insert(k.clone(), o); } None => { base_obj.remove(k); } }
            }
        }
    }
    serde_json::from_value(base).unwrap_or_default()
}
fn load_settings() -> Settings {
    let path = settings_path();
    let mut bak_os = path.as_os_str().to_owned(); bak_os.push(".bak");
    let is_new_install = !path.exists() && !PathBuf::from(bak_os).exists();
    // 主文件损坏先试 .bak 恢复，.bak 也坏才隔离+默认（A3）
    let mut s = match load_json_with_bak(&path) {
        JsonLoad::Main(v) => {
            if v.get("schema_version").and_then(|x| x.as_u64()).map(|n| n > SETTINGS_SCHEMA_VERSION).unwrap_or(false) {
                SETTINGS_FUTURE_VERSION.store(true, Ordering::SeqCst);
                quarantine_file(&path);
            }
            settings_from_value(&v)
        }
        JsonLoad::Bak(v) => {
            note_json_recovery(&path, "设置", true);
            if v.get("schema_version").and_then(|x| x.as_u64()).map(|n| n > SETTINGS_SCHEMA_VERSION).unwrap_or(false) {
                SETTINGS_FUTURE_VERSION.store(true, Ordering::SeqCst);
            }
            settings_from_value(&v)
        }
        JsonLoad::Corrupt => { note_json_recovery(&path, "设置", false); Settings::default() }
        JsonLoad::Missing => Settings::default(),
    };
    if is_new_install {
        // 新装做种有界默认（P1-25 推荐）：分享率1.0/活跃24h/无活跃60分；存量不静默改
        s.bt_seed_ratio_x100 = 100; s.bt_seed_time_mins = 1440; s.bt_seed_idle_mins = 60;
        s.bt_seed_policy_version = 1;
    }
    s.normalize();
    if s.download_dir.is_empty() {
        s.download_dir = default_download_dir().to_string_lossy().into_owned();
    }
    s
}
fn current_settings() -> Settings { app().settings.lock().unwrap_or_else(|e| e.into_inner()).clone() }
/// 剥掉代理 URL 里的密码（保留用户名/主机/端口）：落盘与备份脱敏共用。
fn proxy_url_without_password(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else { return url.to_string() };
    let rest = &url[scheme_end + 3..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else { return url.to_string() };
    let userinfo = &authority[..at];
    let Some(colon) = userinfo.find(':') else { return url.to_string() };
    format!("{}://{}@{}", &url[..scheme_end], &userinfo[..colon], &rest[at + 1..])
}
/// 真正写进设置文件的样子：proxy_url_runtime_only 时剥掉代理密码，
/// 内存里的 Settings 原样保留（本次运行照常走带密码的代理）。
fn settings_for_disk(s: &Settings) -> Settings {
    let mut disk = s.clone();
    if disk.proxy_url_runtime_only {
        disk.proxy_url = proxy_url_without_password(&disk.proxy_url);
    }
    disk
}
fn save_settings_result(s: &Settings) -> Result<(), String> {
    sync_global_speed_limit(s.speed_limit_kbps);
    if SETTINGS_FUTURE_VERSION.load(Ordering::SeqCst) {
        return Err("设置文件是更新版本写的，为防覆盖已只读保护，请升级应用。".into());
    }
    let envelope = serde_json::json!({"schema_version": SETTINGS_SCHEMA_VERSION,
        "settings": settings_for_disk(s)});
    let t = serde_json::to_string_pretty(&envelope).map_err(|e| e.to_string())?;
    atomic_write(&settings_path(), &t).map_err(|e| format!("设置没存上：{e}"))
}
fn save_settings(s: &Settings) {
    if let Err(e) = save_settings_result(s) {
        eprintln!("save_settings: {}", redact_sensitive_text(&e));
    }
}

// ---------- 任务历史持久化（重启不丢） ----------
#[derive(Clone, Default, Serialize, Deserialize)]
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
    save_dir_pinned: bool, // 种子目录已钉死（旧文件没有=false，已有 path 的存量任务恢复时视为已钉）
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
    // ---- 八批合一（全部 default）----
    #[serde(default)] uuid: String,
    #[serde(default)] created_at: u64,
    #[serde(default)] terminal_at: u64,
    #[serde(default)] note: String,
    #[serde(default)] tags: Vec<String>,
    #[serde(default)] desired_name: Option<String>,
    #[serde(default)] desired_dir: Option<String>,
    #[serde(default)] paused_by: String,
    #[serde(default)] error_code: String,
    #[serde(default)] incognito: bool,
    #[serde(default)] auto_unzip: bool,
    #[serde(default)] unzip_state: String,
    #[serde(default)] force_new_copy: bool,
    #[serde(default)] retry_after_until: u64,
    #[serde(default)] retry_after_manual: bool,
    #[serde(default)] link_expires_at: u64,
    #[serde(default)] hash_source: String,
    #[serde(default)] fingerprint_size: u64,
    #[serde(default)] fingerprint_mtime: u64,
    #[serde(default)] integrity_status: String,
    #[serde(default)] delivery_state: String,
    #[serde(default)] delivery_final: Option<String>,
    #[serde(default)] backup_urls: Vec<String>,
    #[serde(default)] is_private: bool,
    #[serde(default)] has_webseeds: bool,
    #[serde(default)] webseeds: Vec<String>,
    #[serde(default)] torrent_source: String,
    #[serde(default)] torrent_file: Option<String>,
    #[serde(default)] uploaded_bytes: u64,
    #[serde(default)] seed_intent: String,
    #[serde(default)] seed_active_ms: u64,
    #[serde(default)] seed_idle_ms: u64,
    #[serde(default)] only_files: Vec<usize>,
    #[serde(default)] task_trackers: Vec<String>,
    #[serde(default)] task_tracker_tiers: Vec<Vec<String>>,
    #[serde(default)] file_list: Vec<(String, u64)>,
    #[serde(default)] upload_limit_kbps: u64,
    #[serde(flatten, default)] extra: serde_json::Map<String, serde_json::Value>,
}
fn tasks_path() -> PathBuf { data_dir().join("liubai-tasks.json") }

fn snapshot_saved_tasks() -> Vec<SavedTask> {
    let app = app();
    // 先克隆任务表（Arc）再组装：组装要逐个锁任务字段、查种子 stats，
    // 全程占着任务表锁会堵住加任务/暂停/列表轮询。
    let tasks: Vec<Arc<TaskEntry>> = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).clone();
    tasks.iter().map(|e| match &e.kind {
        TaskKind::Http(t) => {
            // 先把 path 克隆出来再组装：同一表达式里对 t.path 锁两次会自死锁
            // （临时 MutexGuard 活到整个结构体表达式结束，part_path 再锁就永远等自己）。
            // v0.2.4 加 part_path 时踩中：加任务卡死在 save_tasks，界面报核心没响应。
            let path = t.path.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let part_path = path.as_ref().map(|p| t.part_file(p).to_string_lossy().into_owned());
            let validator = t.validator.lock().unwrap_or_else(|e| e.into_inner()).clone();
            SavedTask {
            id: e.id, kind: "http".into(), url: t.url.clone(), headers: t.headers.clone(),
            name: t.name.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            path: path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            total: t.total.load(Ordering::SeqCst),
            downloaded: t.downloaded.load(Ordering::SeqCst),
            state: *t.state.lock().unwrap_or_else(|e| e.into_inner()),
            error: t.error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            notice: t.notice.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            segments: t.segments.lock().unwrap_or_else(|e| e.into_inner()).iter()
                .filter(|sg| !sg.duplicate_tail.load(Ordering::SeqCst) || sg.tail_settled.load(Ordering::SeqCst))
                .map(|sg| (sg.start, sg.end.load(Ordering::SeqCst), sg.done.load(Ordering::SeqCst))).collect(),
            active_ms: t.clock.snapshot_ms(),
            finished_at: t.finished_at.load(Ordering::SeqCst),
            save_dir: t.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            save_dir_pinned: false,
            speed_limit_kbps: t.speed_limit_kbps.load(Ordering::SeqCst),
            scheduled_at: t.scheduled_at.load(Ordering::SeqCst),
            hash_sha256: t.hash_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            auto_retry_count: t.auto_retry_count.load(Ordering::SeqCst),
            expected_sha256: t.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            category: t.category.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            part_path,
            validator_value: validator.as_ref().map(|v| v.value.clone()),
            validator_is_etag: validator.as_ref().map(|v| v.is_etag).unwrap_or(false),
            validator_restarts: t.validator_restarts.load(Ordering::SeqCst),
            uuid: t.meta.uuid.clone(), created_at: t.meta.created_at,
            terminal_at: t.meta.terminal_at.load(Ordering::SeqCst),
            note: t.meta.note.lock().unwrap_or_else(|e| e.into_inner()).clone(), tags: t.meta.tags.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            desired_name: t.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            desired_dir: t.meta.desired_dir.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            paused_by: t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            error_code: t.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            incognito: t.meta.incognito, auto_unzip: t.meta.auto_unzip,
            unzip_state: t.meta.unzip_state.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            force_new_copy: t.force_new_copy,
            retry_after_until: t.retry_after_until.load(Ordering::SeqCst),
            retry_after_manual: t.retry_after_manual.load(Ordering::SeqCst),
            link_expires_at: t.link_expires_at.load(Ordering::SeqCst),
            hash_source: t.hash_source.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            fingerprint_size: t.fingerprint_size.load(Ordering::SeqCst),
            fingerprint_mtime: t.fingerprint_mtime.load(Ordering::SeqCst),
            integrity_status: t.integrity_status.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            delivery_state: t.delivery_state.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            delivery_final: t.delivery_final.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            backup_urls: t.backup_urls.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            is_private: false, has_webseeds: false, webseeds: Vec::new(),
            torrent_source: String::new(), torrent_file: None, uploaded_bytes: 0,
            seed_intent: String::new(), seed_active_ms: 0, seed_idle_ms: 0,
            only_files: Vec::new(), task_trackers: Vec::new(), task_tracker_tiers: Vec::new(), file_list: Vec::new(),
            upload_limit_kbps: 0, extra: t.meta.extra.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            }
        }
        TaskKind::Torrent(t) => {
            let (mut dl, mut tot) = (t.cached_downloaded.load(Ordering::SeqCst), t.cached_total.load(Ordering::SeqCst));
            if let Some(h) = t.handle.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let st = h.stats();
                // 校验中 progress_bytes 是已校验量，不许写进已下载缓存
                dl = torrent_progress_display(
                    matches!(st.state, librqbit::TorrentStatsState::Initializing),
                    st.progress_bytes, dl).0;
                tot = st.total_bytes;
                t.cached_downloaded.store(dl, Ordering::SeqCst);
                t.cached_total.store(tot, Ordering::SeqCst);
            }
            SavedTask {
                id: e.id, kind: "torrent".into(), url: t.url.clone(), headers: Vec::new(),
                name: t.name.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                path: t.path.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                total: tot, downloaded: dl,
                state: *t.state.lock().unwrap_or_else(|e| e.into_inner()),
                error: t.error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                notice: None, segments: Vec::new(),
                active_ms: t.clock.snapshot_ms(),
                finished_at: t.finished_at.load(Ordering::SeqCst),
                save_dir: t.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                save_dir_pinned: t.save_dir_pinned.load(Ordering::SeqCst),
                speed_limit_kbps: t.speed_limit_kbps.load(Ordering::SeqCst),
                scheduled_at: t.scheduled_at.load(Ordering::SeqCst),
                hash_sha256: None,
                auto_retry_count: t.auto_retry_count.load(Ordering::SeqCst),
                expected_sha256: None,
                category: t.category.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                part_path: None,
                validator_value: None,
                validator_is_etag: false,
                validator_restarts: 0,
                uuid: t.meta.uuid.clone(), created_at: t.meta.created_at,
                terminal_at: t.meta.terminal_at.load(Ordering::SeqCst),
                note: t.meta.note.lock().unwrap_or_else(|e| e.into_inner()).clone(), tags: t.meta.tags.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                desired_name: t.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                desired_dir: t.meta.desired_dir.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                paused_by: t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                error_code: t.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                incognito: t.meta.incognito, auto_unzip: t.meta.auto_unzip,
                unzip_state: t.meta.unzip_state.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                force_new_copy: false, retry_after_until: 0, retry_after_manual: false,
                link_expires_at: 0, hash_source: String::new(), fingerprint_size: 0,
                fingerprint_mtime: 0, integrity_status: String::new(),
                delivery_state: String::new(), delivery_final: None, backup_urls: Vec::new(),
                is_private: t.is_private.load(Ordering::SeqCst),
                has_webseeds: t.has_webseeds.load(Ordering::SeqCst),
                webseeds: t.webseeds.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                torrent_source: t.torrent_source.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                torrent_file: t.torrent_file.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                uploaded_bytes: t.uploaded_bytes.load(Ordering::SeqCst),
                seed_intent: t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                seed_active_ms: t.seed_active_ms.load(Ordering::SeqCst),
                seed_idle_ms: t.seed_idle_ms.load(Ordering::SeqCst),
                only_files: t.only_files.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                task_trackers: t.task_trackers.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                task_tracker_tiers: t.task_tracker_tiers.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                file_list: t.file_list.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                upload_limit_kbps: t.upload_limit_kbps.load(Ordering::SeqCst),
                extra: t.meta.extra.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            }
        }
    }).collect()
}

fn save_tasks_result() -> Result<(), String> {
    static SAVE_LOCK: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    let mut last = SAVE_LOCK.get_or_init(|| Mutex::new(None))
        .lock().unwrap_or_else(|e| e.into_inner());
    if TASKS_FUTURE_VERSION.load(Ordering::SeqCst) {
        return Err("任务文件是更新版本写的，为防覆盖已只读保护，请升级应用。".into());
    }
    // 完成任务段表瘦身（P1-3）：Done 不再持久化段明细
    let mut saved = snapshot_saved_tasks();
    for t in &mut saved {
        if t.state == TaskState::Done { t.segments.clear(); }
    }
    let envelope = serde_json::json!({"schema_version": TASKS_SCHEMA_VERSION,
        "tasks": saved, "unknown_records": preserved_unknown_tasks()
            .lock().unwrap_or_else(|e| e.into_inner()).clone()});
    let text = serde_json::to_string(&envelope).map_err(|e| e.to_string())?;
    if last.as_deref() == Some(text.as_str()) && tasks_path().exists() {
        return Ok(());
    }
    atomic_write(&tasks_path(), &text).map_err(|e| format!("任务没存上：{e}"))?;
    *last = Some(text);
    Ok(())
}
fn save_tasks() {
    if let Err(e) = save_tasks_result() {
        eprintln!("save_tasks: {}", redact_sensitive_text(&e));
    }
}
fn tasks_from_value(v: &serde_json::Value) -> Vec<SavedTask> {
    // 逐条容错（P0-9）：坏一条/未知 kind 隔离保留原文，其余照常恢复
    let arr: Vec<serde_json::Value> = if let Some(a) = v.as_array() { a.clone() }
        else if let Some(a) = v.get("tasks").and_then(|x| x.as_array()) {
            if let Some(u) = v.get("unknown_records").and_then(|x| x.as_array()) {
                *preserved_unknown_tasks().lock().unwrap_or_else(|e| e.into_inner()) = u.clone();
            }
            a.clone()
        } else { Vec::new() };
    let mut out = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for rec in arr {
        let kind = rec.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        if kind != "http" && kind != "torrent" {
            preserved_unknown_tasks().lock().unwrap_or_else(|e| e.into_inner()).push(rec);
            continue;
        }
        match serde_json::from_value::<SavedTask>(rec.clone()) {
            Ok(mut st) => {
                if !seen_ids.insert(st.id) {
                    preserved_unknown_tasks().lock().unwrap_or_else(|e| e.into_inner()).push(rec);
                    continue;
                }
                if st.kind == "http" && !st.segments.is_empty() {
                    match sanitize_segments(st.total, &st.segments) {
                        Some(segs) => {
                            st.downloaded = segs.iter().map(|x| x.2).sum();
                            st.segments = segs;
                        }
                        None => {
                            st.segments.clear(); st.downloaded = 0;
                            if st.state != TaskState::Done {
                                st.state = TaskState::Paused;
                                st.notice = Some("续传账本对不上（段重叠），已清账本，点继续整份重下。".into());
                            }
                        }
                    }
                }
                out.push(st);
            }
            Err(_) => {
                quarantine_file(&tasks_path());
                preserved_unknown_tasks().lock().unwrap_or_else(|e| e.into_inner()).push(rec);
            }
        }
    }
    out
}
fn load_tasks() -> (Vec<Arc<TaskEntry>>, u64) {
    let path = tasks_path();
    // 主文件损坏先试 .bak 恢复，.bak 也坏才隔离+空表（A3）
    let list: Vec<SavedTask> = match load_json_with_bak(&path) {
        JsonLoad::Main(v) => {
            if v.get("schema_version").and_then(|x| x.as_u64()).map(|n| n > TASKS_SCHEMA_VERSION).unwrap_or(false) {
                TASKS_FUTURE_VERSION.store(true, Ordering::SeqCst);
                quarantine_file(&path);
            }
            tasks_from_value(&v)
        }
        JsonLoad::Bak(v) => {
            note_json_recovery(&path, "任务表", true);
            if v.get("schema_version").and_then(|x| x.as_u64()).map(|n| n > TASKS_SCHEMA_VERSION).unwrap_or(false) {
                TASKS_FUTURE_VERSION.store(true, Ordering::SeqCst);
            }
            tasks_from_value(&v)
        }
        JsonLoad::Corrupt => { note_json_recovery(&path, "任务表", false); Vec::new() }
        JsonLoad::Missing => Vec::new(),
    };
    let max_id = list.iter().map(|t| t.id).max().unwrap_or(0);
    (list.into_iter().map(|st| entry_from_saved(st, None)).collect(), max_id)
}

// ---------- 统计账本（P1-43 核心）：累计不回退、日聚合、域名账本可关可清 ----------
fn stats_path() -> PathBuf { data_dir().join("liubai-stats.json") }
fn day_key(unix: u64, tz_offset_mins: i64) -> String {
    let local = (unix as i64 + tz_offset_mins * 60).max(0) as u64;
    let days = local / 86400;
    // civil from days
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}
fn load_stats() -> serde_json::Value {
    parse_with_bak::<serde_json::Value>(&stats_path())
        .unwrap_or_else(|| serde_json::json!({"schema_version":1,"total_downloaded":0,"total_uploaded":0,"days":{},"domains":{}}))
}
fn record_stats_download(bytes: u64, host: Option<&str>) {
    if bytes == 0 { return; }
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _g = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
    let settings = current_settings();
    let mut st = load_stats();
    st["total_downloaded"] = serde_json::json!(st["total_downloaded"].as_u64().unwrap_or(0) + bytes);
    let day = day_key(now_unix(), settings.tz_offset_mins);
    let d = st["days"][&day].clone();
    st["days"][&day] = serde_json::json!({
        "downloaded": d["downloaded"].as_u64().unwrap_or(0) + bytes,
        "uploaded": d["uploaded"].as_u64().unwrap_or(0),
        "tasks": d["tasks"].as_u64().unwrap_or(0) + 1});
    if settings.domain_stats_enabled {
        if let Some(h) = host.filter(|h| !h.is_empty()) {
            let cur = st["domains"][h].as_u64().unwrap_or(0);
            st["domains"][h] = serde_json::json!(cur + bytes);
        }
    }
    // 日聚合只留 400 天
    if let Some(days) = st["days"].as_object_mut() {
        if days.len() > 400 {
            let mut keys: Vec<String> = days.keys().cloned().collect();
            keys.sort();
            for k in keys.into_iter().take(days.len() - 400) { days.remove(&k); }
        }
    }
    let _ = atomic_write(&stats_path(), &st.to_string());
}
fn merge_stats_max(a: &serde_json::Value, b: &serde_json::Value) -> serde_json::Value {
    // 备份合并取大不回退（域名账本不进备份，这里只合总量与日聚合）
    let mut out = a.clone();
    for k in ["total_downloaded", "total_uploaded"] {
        out[k] = serde_json::json!(a[k].as_u64().unwrap_or(0).max(b[k].as_u64().unwrap_or(0)));
    }
    if let Some(days) = b["days"].as_object() {
        for (day, v) in days {
            let cur = out["days"][day].clone();
            out["days"][day] = serde_json::json!({
                "downloaded": cur["downloaded"].as_u64().unwrap_or(0).max(v["downloaded"].as_u64().unwrap_or(0)),
                "uploaded": cur["uploaded"].as_u64().unwrap_or(0).max(v["uploaded"].as_u64().unwrap_or(0)),
                "tasks": cur["tasks"].as_u64().unwrap_or(0).max(v["tasks"].as_u64().unwrap_or(0))});
        }
    }
    out
}
/// 完成收口（地基）：所有 Done 跃迁只走这里——时钟/时间/清错/指纹/journal/落盘/补位。
fn mark_done_http(task: &Arc<HttpTask>) {
    let now = now_unix();
    if task.finished_at.load(Ordering::SeqCst) == 0 {
        task.finished_at.store(now, Ordering::SeqCst);
    }
    task.meta.terminal_at.store(now, Ordering::SeqCst);
    task.clock.stop();
    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
    *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Done;
    task.meta.rev.fetch_add(1, Ordering::SeqCst);
    if let Some(p) = task.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        if let Ok(m) = std::fs::metadata(&p) {
            task.fingerprint_size.store(m.len(), Ordering::SeqCst);
            if let Ok(mt) = m.modified() {
                if let Ok(d) = mt.duration_since(std::time::UNIX_EPOCH) {
                    task.fingerprint_mtime.store(d.as_secs(), Ordering::SeqCst);
                }
            }
        }
        *task.integrity_status.lock().unwrap_or_else(|e| e.into_inner()) = "ok".into();
    }
    journal_append("done_http", task.id, &task.name.lock().unwrap_or_else(|e| e.into_inner()).clone());
    record_stats_download(task.total.load(Ordering::SeqCst), host_of(&task.url).as_deref());
    let _ = save_tasks_result();
    promote_queued();
}
fn mark_done_torrent(task: &Arc<TorrentTask>) {
    let now = now_unix();
    if task.finished_at.load(Ordering::SeqCst) == 0 {
        task.finished_at.store(now, Ordering::SeqCst);
    }
    task.meta.terminal_at.store(now, Ordering::SeqCst);
    task.clock.stop();
    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
    *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Done;
    task.meta.rev.fetch_add(1, Ordering::SeqCst);
    journal_append("done_torrent", task.id, &task.name.lock().unwrap_or_else(|e| e.into_inner()).clone());
    record_stats_download(task.cached_total.load(Ordering::SeqCst), None);
    let _ = save_tasks_result();
    promote_queued();
}
/// 由持久化记录恢复任务（启动加载与备份导入共用）。
/// 下载中/探测中/排队恢复为已暂停可续传；定时任务保持定时（到点由后台 tick 启动，
/// 过期未执行的重启后 tick 立刻启动）；已完成但文件不在了标失败。
fn entry_from_saved(st: SavedTask, id_override: Option<u64>) -> Arc<TaskEntry> {
    let id = id_override.unwrap_or(st.id);
    let meta = meta_from_saved(&st);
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
            // 存量任务：已有落盘 path 说明目录早已定死，没记 save_dir 就从 path 父目录补钉
            save_dir: Mutex::new(st.save_dir.clone().or_else(|| {
                st.path.as_ref().and_then(|p| Path::new(p).parent())
                    .map(|d| d.to_string_lossy().into_owned())
                    .filter(|d| !d.is_empty())
            })),
            save_dir_pinned: AtomicBool::new(st.save_dir_pinned || st.path.is_some()),
            speed_limit_kbps: AtomicU64::new(st.speed_limit_kbps),
            scheduled_at: AtomicU64::new(st.scheduled_at),
            auto_retry_count: AtomicU32::new(st.auto_retry_count),
            next_retry_at: AtomicU64::new(0),
            path: Mutex::new(st.path.clone()),
            category: Mutex::new(st.category.clone()),
            meta,
            generation: AtomicU64::new(0), adding: AtomicBool::new(false),
            is_private: AtomicBool::new(st.is_private), in_private_session: AtomicBool::new(st.is_private),
            has_webseeds: AtomicBool::new(st.has_webseeds || !st.webseeds.is_empty()),
            webseeds: Mutex::new(st.webseeds.clone()),
            torrent_source: Mutex::new(st.torrent_source.clone()),
            torrent_file: Mutex::new(st.torrent_file.clone()),
            uploaded_bytes: AtomicU64::new(st.uploaded_bytes),
            seed_intent: Mutex::new(st.seed_intent.clone()),
            seed_active_ms: AtomicU64::new(st.seed_active_ms),
            seed_idle_ms: AtomicU64::new(st.seed_idle_ms),
            last_upload_snapshot: AtomicU64::new(0),
            last_seed_tick: Mutex::new(None),
            probe_started_at: AtomicU64::new(0),
            only_files: Mutex::new(st.only_files.clone()),
            task_trackers: Mutex::new(st.task_trackers.clone()),
            task_tracker_tiers: Mutex::new(st.task_tracker_tiers.clone()),
            file_list: Mutex::new(st.file_list.clone()),
            upload_limit_kbps: AtomicU64::new(st.upload_limit_kbps),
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
            url: normalize_http_url(&st.url), headers: sanitize_external_headers(&st.headers),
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
        conn_cap_at: AtomicU64::new(0),
        cap_source: Mutex::new("none".into()),
        http_403_count: AtomicUsize::new(0),
        http_429_count: AtomicUsize::new(0),
        http_503_count: AtomicUsize::new(0),
        force_new_copy: st.force_new_copy,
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
            meta,
            retry_after_until: AtomicU64::new(st.retry_after_until),
            retry_after_manual: AtomicBool::new(st.retry_after_manual),
            link_expires_at: AtomicU64::new(st.link_expires_at),
            hash_source: Mutex::new(st.hash_source.clone()),
            fingerprint_size: AtomicU64::new(st.fingerprint_size),
            fingerprint_mtime: AtomicU64::new(st.fingerprint_mtime),
            integrity_status: Mutex::new(st.integrity_status.clone()),
            delivery_state: Mutex::new(st.delivery_state.clone()),
            delivery_final: Mutex::new(st.delivery_final.clone()),
            backup_urls: Mutex::new(st.backup_urls.iter().map(|u| normalize_http_url(u)).collect()),
            speed_ema: Mutex::new((Instant::now(), downloaded, 0.0)),
            host_gate_wait_ms: AtomicU64::new(0),
            active_url: Mutex::new(String::new()),
            mirror_used: Mutex::new(String::new()),
            mirror_tried: Mutex::new(Vec::new()),
            hash_progress: AtomicU64::new(0),
            stream_hasher: Mutex::new(None),
            stream_hash_failed: AtomicBool::new(false),
        })) })
    }
}

// ---------- 直链探测 ----------
#[derive(Clone)]
pub struct Probe {
    pub total: Option<u64>,
    pub range_ok: bool,
    pub range_conclusive: bool, // Range 支持与否已实证（206/Range回200/HEAD带Accept-Ranges），false=探测被403/429/重置打断、结论未知
    pub filename: String,
    pub content_type: String,
    pub status: u16,
    pub final_url: String,
    pub validator: Option<Validator>, // 探测响应带的强 ETag/Last-Modified（弱 ETag 已滤掉）
    pub attachment: bool, // Content-Disposition: attachment
    pub digest_sha256: Option<String>, // Repr-Digest/GitHub digest（P1-47）
    pub digest_source: String,
    pub content_encoding: String, // 服务器硬回的编码（gzip/br/zstd…），空=identity；有编码时 total 不可信、禁止分段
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
    let host = host.trim().trim_matches(['[', ']']).to_lowercase()
        .trim_end_matches('.').to_string();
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
        let entry_host = entry_host.trim_start_matches('.').trim_matches(['[', ']'])
            .trim_end_matches('.');
        // NO_PROXY 填中文域名也要能匹配 punycode host（借 Url 解析做 IDNA）
        let entry_host = url::Url::parse(&format!("http://{entry_host}/"))
            .ok().and_then(|u| u.host_str().map(|h| h.to_lowercase()
                .trim_end_matches('.').to_string()))
            .unwrap_or_else(|| entry_host.to_string());
        if host == entry_host || host.ends_with(&format!(".{entry_host}")) {
            return true;
        }
    }
    false
}
/// 这个 URL 是否绕过代理直连：读 NO_PROXY/no_proxy 环境变量，localhost 永远直连。
/// 手动设置的代理同样豁免（本地服务走代理必失败，附带发现的根因）。
fn proxy_bypassed(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(&normalize_http_url(url)) else { return false };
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
/// 解析代理 URL：空=不走代理；格式不对明确报错，绝不静默改直连
/// （旧版 Proxy::new(...).ok() 把坏代理吞成直连，用户以为走着代理其实裸奔）。
fn parse_proxy_url(url: &str) -> Result<Option<ureq::Proxy>, String> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(None);
    }
    ureq::Proxy::new(url).map(Some).map_err(|_| {
        "代理地址格式不对，要像 http://127.0.0.1:7890 或 socks5h://127.0.0.1:1080，没保存、也没改成直连。".to_string()
    })
}
fn agent_for_url_family_timeouts_r(url: &str, family: ConnFamily, connect_secs: u64, recv_secs: u64, max_redirects: u32) -> Result<ureq::Agent, ureq::Error> {
    // 按（有效代理， 超时）缓存 Agent：连接池复用，设置改了自动换新 Agent 生效
    let proxy_manual = app().settings.lock().unwrap_or_else(|e| e.into_inner()).proxy_url.clone();
    let (proxy_url, _source) = effective_proxy_for_url(&proxy_manual, url);
    // 缓存几条（直连/走代理各一份），豁免与非豁免交替时不反复重建丢连接池
    static AGENT: OnceLock<Mutex<Vec<(String, u64, u64, u8, u32, ureq::Agent)>>> = OnceLock::new();
    let cache = AGENT.get_or_init(|| Mutex::new(Vec::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, _, _, _, ag)) = guard.iter().find(|(p, c, r, f, mr, _)| *p == proxy_url && *c == connect_secs && *r == recv_secs && *f == family.cache_key() && *mr == max_redirects) {
        return Ok(ag.clone());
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
        .max_redirects(max_redirects)
        .http_status_as_error(false)
        // ureq 默认每主机只留 3 条空闲连接、总共 10 条、15 秒过期：16 段下载
        // 段完成/暂停恢复/重试成波时多出的连接被关掉，下次重走 TCP+TLS 握手。
        // 放宽到每主机 32、总 64、60 秒，空闲连接只占少量缓冲内存。
        .max_idle_connections(64)
        .max_idle_connections_per_host(32)
        .max_idle_age(Duration::from_secs(60))
        .ip_family(family.ip_family())
        // 同域重定向保留 Authorization（跨域仍删，防凭据泄给第三方）：
        // ureq 默认 Never，同域 302 也删，登录态直链第一跳就丢凭据。
        .redirect_auth_headers(ureq::config::RedirectAuthHeaders::SameHost)
        .tls_config(tls);
    // 必须显式设置（含 None）：ureq 默认自己读环境变量代理，
    // 不显式关掉的话 localhost/NO_PROXY 豁免会被它绕回去。
    // 代理格式不对直接报错，绝不静默直连。
    builder = builder.proxy(parse_proxy_url(&proxy_url).map_err(|_| ureq::Error::InvalidProxyUrl)?);
    let ag: ureq::Agent = builder.build().into();
    guard.push((proxy_url, connect_secs, recv_secs, family.cache_key(), max_redirects, ag.clone()));
    if guard.len() > 12 {
        guard.remove(0);
    }
    Ok(ag)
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
/// DNS 类错误是否值得换 IP 族重试：HostNotFound 必换（记的族与 DNS 单族
/// 答案不匹配时，限定族解析直接判死，换族可能拿到另一族答案）；
/// 解析超时只在已限定族时换（Any 都超时了再逐族试只会多烧两轮超时）。
fn is_dns_family_error(e: &ureq::Error, family: ConnFamily) -> bool {
    match e {
        ureq::Error::HostNotFound => true,
        ureq::Error::Timeout(ureq::Timeout::Resolve) => family != ConnFamily::Any,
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
fn call_with_family_fallback_timed<T>(url: &str, timeouts: Option<(u64, u64)>, make: impl FnMut(ureq::Agent) -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
    call_with_family_fallback_r(url, timeouts, 10, make)
}
fn call_with_family_fallback_r<T>(url: &str, timeouts: Option<(u64, u64)>, max_redirects: u32, mut make: impl FnMut(ureq::Agent) -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
    let host = host_of(url);
    let remembered = host.as_ref().and_then(|h| family_memory().lock().unwrap_or_else(|e| e.into_inner()).get(h).copied());
    let mut last_err: Option<ureq::Error> = None;
    for family in family_order(remembered) {
        // 代理格式不对是确定性错误，换族也没用，直接报错（不静默直连）
        let ag = match timeouts {
            Some((connect, recv)) => agent_for_url_family_timeouts_r(url, family, connect, recv, max_redirects)?,
            // None 也必须尊重 max_redirects：手动跟跳的下载段传 0，
            // 旧版走默认 10 自动跟跳会把敏感头带过跨域跳转（A4）
            None => {
                let timeout = app().settings.lock().unwrap_or_else(|e| e.into_inner()).connect_timeout_secs;
                agent_for_url_family_timeouts_r(url, family, timeout, timeout.saturating_mul(2).max(30), max_redirects)?
            }
        };
        match make(ag) {
            Ok(v) => {
                if let Some(h) = &host {
                    let mut mem = family_memory().lock().unwrap_or_else(|e| e.into_inner());
                    if mem.len() > 256 {
                        mem.clear();
                    }
                    mem.insert(h.clone(), family);
                }
                return Ok(v);
            }
            Err(e) => {
                if is_dns_family_error(&e, family) {
                    // DNS 失败说明记的族可能已不适用：清记忆，下次从 Any 重新探
                    if let Some(h) = &host {
                        family_memory().lock().unwrap_or_else(|e| e.into_inner()).remove(h);
                    }
                    eprintln!("[BlankDown] DNS 解析失败（{e}），清 IP 族记忆换族重试");
                    last_err = Some(e);
                    continue;
                }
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
fn agent_timed_for_url(connect_secs: u64, global_secs: u64, url: &str) -> Result<ureq::Agent, ureq::Error> {
    agent_timed_for_url_r(connect_secs, global_secs, url, 10)
}
fn agent_timed_for_url_r(connect_secs: u64, global_secs: u64, url: &str, max_redirects: u32) -> Result<ureq::Agent, ureq::Error> {
    let proxy_manual = app().settings.lock().unwrap_or_else(|e| e.into_inner()).proxy_url.clone();
    let (proxy_url, _source) = effective_proxy_for_url(&proxy_manual, url);
    agent_timed_with_proxy(connect_secs, global_secs, &proxy_url, max_redirects)
}
/// 显式指定代理建 Agent（proxy_test 一次性探活输入框值用）：空串=真直连
/// （不读系统环境变量代理），不落盘、不改设置。
fn agent_timed_with_proxy(connect_secs: u64, global_secs: u64, proxy_url: &str, max_redirects: u32) -> Result<ureq::Agent, ureq::Error> {
    #[cfg(not(target_os = "android"))]
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    #[cfg(target_os = "android")]
    let tls = ureq::tls::TlsConfig::builder().build();
    let mut builder = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(connect_secs)))
        .timeout_recv_response(Some(Duration::from_secs(global_secs)))
        .timeout_recv_body(Some(Duration::from_secs(global_secs)))
        .timeout_global(Some(Duration::from_secs(global_secs)))
        .max_redirects(max_redirects)
        .http_status_as_error(false)
        .redirect_auth_headers(ureq::config::RedirectAuthHeaders::SameHost)
        .tls_config(tls);
    // 必须显式设置（含 None）：ureq 默认自己读环境变量代理，
    // 不显式关掉的话 localhost/NO_PROXY 豁免会被它绕回去。
    builder = builder.proxy(parse_proxy_url(proxy_url).map_err(|_| ureq::Error::InvalidProxyUrl)?);
    Ok(builder.build().into())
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
            // 手动跟跳跨 host 剥敏感头（A4），与探测/下载同一口径
            let Ok(ag) = agent_timed_for_url_r(5, 8, &url, 0) else { return };
            let followed = get_follow_redirects(&url, &headers, 10, |cur, active| {
                let mut req = ag.get(cur).header("User-Agent", ua.as_str())
                    .header("Accept-Encoding", ACCEPT_ENCODING_IDENTITY).header("Range", "bytes=0-262143");
                for (k, v) in active.iter().filter(|(k, _)| !is_reserved_header(k)) {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.call()
            });
            if let Ok((resp, _final_url)) = followed {
                let status = resp.status().as_u16();
                let encoded = !content_encodings(resp.headers()).is_empty()
                    || is_multipart_byteranges(resp.headers().get("content-type")
                        .and_then(|v| v.to_str().ok()));
                if (status == 206 || status == 200) && !encoded {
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
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }
    fn reserve(&self, n: u64, kbps: u64) -> Duration {
        if kbps == 0 || n == 0 {
            return Duration::ZERO;
        }
        let mut next = self.slot.lock().unwrap_or_else(|e| e.into_inner());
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
    let settings = current_settings();
    let night = night_limit_now(&settings, now_unix());
    let mut global = global_speed_limit_kbps();
    if night > 0 { global = if global == 0 { night } else { global.min(night) }; }
    let boosted = task.meta.boost_until.load(Ordering::SeqCst) > now_unix();
    if !boosted && BOOST_ACTIVE_UNTIL.load(Ordering::SeqCst) > now_unix() && global > 0 {
        global = (global / 2).max(16); // Boost 让路：非加速任务让出一半全局预算
    }
    let wait_global = global_limiter().reserve(n, global);
    let task_limit = if boosted { 0 } else { clamp_speed_limit_kbps(task.speed_limit_kbps.load(Ordering::SeqCst)) };
    let wait_task = task.limiter.reserve(n, task_limit);
    let wait = wait_global.max(wait_task);
    if !wait.is_zero() {
        std::thread::sleep(wait);
    }
}

fn is_attachment(headers: &ureq::http::HeaderMap) -> bool {
    headers.get("content-disposition").and_then(|v| v.to_str().ok())
        .map(|cd| cd.trim().to_lowercase().starts_with("attachment")).unwrap_or(false)
}
/// Repr-Digest / GitHub digest 解析（P1-47）：只收 sha-256，Content-Digest 不误收。
fn digest_from_headers(headers: &ureq::http::HeaderMap) -> (Option<String>, String) {
    if let Some(v) = headers.get("repr-digest").and_then(|v| v.to_str().ok()) {
        if let Some(hex) = parse_repr_digest(v) { return (Some(hex), "repr_digest".into()); }
    }
    if let Some(v) = headers.get("digest").and_then(|v| v.to_str().ok()) {
        // GitHub: sha256=<hex>
        for part in v.split(',') {
            if let Some(hex) = part.trim().strip_prefix("sha256=") {
                let hex = hex.trim().to_lowercase();
                if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    return (Some(hex), "github_digest".into());
                }
            }
        }
    }
    (None, String::new())
}
fn parse_repr_digest(v: &str) -> Option<String> {
    // sha-256=:base64: 或 sha-256=hex（RFC9530 结构化字段）
    for part in v.split(',') {
        let part = part.trim();
        let Some(rest) = part.strip_prefix("sha-256=") else { continue };
        let rest = rest.trim();
        if let Some(b64) = rest.strip_prefix(':').and_then(|r| r.strip_suffix(':')) {
            if let Some(bytes) = base64_decode(b64) {
                if bytes.len() == 32 {
                    return Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
                }
            }
        } else {
            let hex = rest.trim_matches('"').to_lowercase();
            if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) { return Some(hex); }
        }
    }
    None
}
/// Content-Disposition 参数解析：引号内分号不切、参数名大小写不敏感（P1-24）。
fn cd_params(cd: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut parts = Vec::new();
    let mut chars = cd.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // quoted-pair：引号内 \" \\ 是字面字符，不结束引号也不切分号
            '\\' if in_q => {
                if let Some(&next) = chars.peek() {
                    if next == '"' || next == '\\' {
                        cur.push(chars.next().unwrap());
                        continue;
                    }
                }
                cur.push(c);
            }
            '"' => { in_q = !in_q; cur.push(c); }
            ';' if !in_q => { parts.push(cur.clone()); cur.clear(); }
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    for part in parts.into_iter().skip(1) {
        if let Some((k, v)) = part.split_once('=') {
            let v = v.trim();
            // 只剥一层包围引号，名字内部的引号保留给净化处理
            let v = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(v);
            out.push((k.trim().to_lowercase(), v.to_string()));
        }
    }
    out
}
/// RFC 5987/8187 ext-value 解码：charset'language'value。
/// charset 只认 UTF-8（严格校验，坏字节不拿乱码当真名）与 ISO-8859-1
/// 兜底；语言段可空可非空、忽略；+ 是字面加号不转空格；% 必须跟两位
/// 十六进制，畸形返回 None 让调用方回退普通 filename。
fn decode_rfc5987(value: &str) -> Option<String> {
    let mut parts = value.trim().splitn(3, '\'');
    let charset = parts.next()?.trim().to_ascii_lowercase();
    let _language = parts.next()?;
    let encoded = parts.next()?;
    let bytes = percent_decode_bytes_strict(encoded)?;
    match charset.as_str() {
        "utf-8" | "utf8" => String::from_utf8(bytes).ok(),
        "iso-8859-1" | "iso8859-1" | "latin1" => {
            Some(bytes.iter().map(|b| *b as char).collect())
        }
        _ => None,
    }
}
/// 严格百分号解码成字节：% 后不是两位十六进制即畸形返回 None。
fn percent_decode_bytes_strict(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() { return None; }
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}
/// 普通 filename 的百分号处理：默认不解码（字面 %E4 可能是真名），
/// 仅当整串含 %XX 且严格解码后是合法 UTF-8 非 ASCII（典型中文名被
/// 服务器塞进普通 filename）才采用解码结果。
fn plain_filename_decode(v: &str) -> String {
    if v.contains('%') {
        if let Some(bytes) = percent_decode_bytes_strict(v) {
            if let Ok(decoded) = String::from_utf8(bytes) {
                if decoded.chars().any(|c| !c.is_ascii()) {
                    return decoded;
                }
            }
        }
    }
    v.to_string()
}
fn filename_from_cd(cd: &str) -> Option<String> {
    let params = cd_params(cd);
    // filename* 优先（中文名正路）；解码失败/为空/净化后为空回退 filename，
    // 不把乱码或空名当真名落盘。重复参数取首个能解的。
    for (k, v) in &params {
        if k == "filename*" {
            if let Some(name) = decode_rfc5987(v) {
                // sanitize 会把空名兜底成 download，必须先判空才不抢回退
                if !name.trim().is_empty() && name.trim() != "." && name.trim() != ".." {
                    return Some(sanitize_filename(&name));
                }
            }
        }
    }
    for (k, v) in &params {
        if k == "filename" && !v.trim().is_empty() {
            return Some(sanitize_filename(&plain_filename_decode(v)));
        }
    }
    None
}
fn filename_from(url: &str, headers: &ureq::http::HeaderMap) -> String {
    if let Some(cd) = headers.get("content-disposition").and_then(|v| v.to_str().ok()) {
        if let Some(name) = filename_from_cd(cd) {
            if !name.is_empty() { return name; }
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
        out.push(bytes[i]); // + 在路径/CD 里是字面加号，不转空格（P1-24）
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
    let mut cache = probe_cache().lock().unwrap_or_else(|e| e.into_inner());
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
    let mut cache = probe_cache().lock().unwrap_or_else(|e| e.into_inner());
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
    let t = app().settings.lock().unwrap_or_else(|e| e.into_inner()).connect_timeout_secs;
    (t.min(10), t.saturating_mul(2).clamp(5, 15))
}

fn probe_mode(url: &str, extra_headers: &[(String, String)], head_only: bool) -> Result<Probe, String> {
    let normalized = normalize_http_url(url);
    let url = normalized.as_str();
    let clean_headers = sanitize_external_headers(extra_headers);
    let extra_headers = clean_headers.as_slice();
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
                let conclusive = p.range_conclusive;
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
/// 探测手动跟重定向（P1-24）：final_url 修真、最多 20 跳、循环中文不可重试；
/// 跨 host 剥敏感自定义头（A4，见 get_follow_redirects）。
fn probe_call_follow(url: &str, extra: &[(String, String)], ua: &str, head: bool)
    -> Result<(ureq::http::Response<ureq::Body>, String), String> {
    get_follow_redirects(url, extra, 20, |cur, active| {
        let cur = cur.to_string();
        let active = active.to_vec();
        call_with_family_fallback_r(&cur, Some(probe_timeouts()), 0, |ag| {
            let mut req = if head { ag.head(&cur) } else { ag.get(&cur) }
                .header("User-Agent", ua).header("Accept-Encoding", ACCEPT_ENCODING_IDENTITY);
            if !head { req = req.header("Range", "bytes=0-0"); }
            for (k, v) in &active { if !is_reserved_header(k) { req = req.header(k.as_str(), v.as_str()); } }
            req.call()
        })
    })
}
fn probe_head(url: &str, extra: &[(String, String)], ua: &str) -> HeadOutcome {
    let result = probe_call_follow(url, extra, ua, true);
    match result {
        Ok((resp, final_url)) => {
            let status = resp.status().as_u16();
            if status >= 400 {
                // 处置表文案：451/407/408/425 各说各的，不一律「链接失效」
                return HeadOutcome::Failed(http_status_message(status));
            }
            let h = resp.headers();
            let encodings = content_encodings(h);
            let encoded = !encodings.is_empty();
            // 有编码时 Content-Length 是压缩后长度，不是文件总长；且禁止分段。
            // 声明重复不一致时总长不可信，按未知处理靠 Range 探测兜底。
            let total = if encoded { None } else {
                content_length_header(h).ok().flatten()
            };
            let ct = h.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
            let range_ok = !encoded && !is_multipart_byteranges(Some(ct)) && h
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.to_lowercase().contains("bytes"))
                .unwrap_or(false);
            let probe = Probe {
                total,
                range_ok,
                range_conclusive: range_ok,
                filename: filename_from(url, h),
                content_type: h.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string(),
                status,
                final_url,
                validator: validator_from_response(h),
                attachment: is_attachment(h),
                digest_sha256: digest_from_headers(h).0,
                digest_source: digest_from_headers(h).1,
                content_encoding: encodings.join(","),
            };
            if encoded || (total.is_some() && range_ok) {
                HeadOutcome::Conclusive(probe)
            } else {
                HeadOutcome::Inconclusive(probe)
            }
        }
        Err(e) => HeadOutcome::Failed(e),
    }
}
fn probe_range(url: &str, extra: &[(String, String)], ua: &str) -> Result<Probe, String> {
    let (mut resp, final_url) = probe_call_follow(url, extra, ua, false)?;
    let status = resp.status().as_u16();
    let h = resp.headers().clone();
    let ct = h.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let filename = filename_from(url, &h);
    let validator = validator_from_response(&h);
    let attachment = is_attachment(&h);
    let digest = digest_from_headers(&h);
    let encodings = content_encodings(&h);
    let encoding = encodings.join(",");
    if status == 206 && (is_multipart_byteranges(Some(&ct)) || !encodings.is_empty()) {
        // multipart 打包或压缩切片都不是文件字节：不判支持分段，
        // 结论已实证（降级单连接），不读 body 防把打包内容当文件
        return Ok(Probe { total: None, range_ok: false, range_conclusive: true, filename,
            content_type: ct, status, final_url, validator, attachment,
            digest_sha256: digest.0, digest_source: digest.1, content_encoding: encoding });
    }
    if status == 206 {
        // 校验 Content-Range 真的是从 0 开始，假 206 不当支持分段
        let cr = h.get("content-range").and_then(|v| v.to_str().ok()).and_then(parse_content_range);
        let _ = resp.body_mut().read_to_vec();
        return match cr {
            Some((0, _, total)) => Ok(Probe { total, range_ok: true, range_conclusive: true, filename, content_type: ct, status, final_url: final_url.clone(), validator, attachment, digest_sha256: digest.0.clone(), digest_source: digest.1.clone(), content_encoding: encoding.clone() }),
            _ => Ok(Probe { total: None, range_ok: false, range_conclusive: false, filename, content_type: ct, status, final_url: final_url.clone(), validator, attachment, digest_sha256: digest.0.clone(), digest_source: digest.1.clone(), content_encoding: encoding.clone() }),
        };
    }
    if status == 200 {
        // 有编码时 Content-Length 是压缩长度，总长未知；声明不一致同样未知
        let total = if encodings.is_empty() {
            content_length_header(&h).ok().flatten()
        } else { None };
        // 不读 body，避免把整个文件下下来；直接丢弃连接
        return Ok(Probe { total, range_ok: false, range_conclusive: true, filename, content_type: ct, status, final_url, validator, attachment, digest_sha256: digest.0, digest_source: digest.1, content_encoding: encoding });
    }
    if status == 416 {
        // 空文件 Range 0-0 回 416 */0：总长 0 已实证，不是链接失效
        if let Some(n) = h.get("content-range").and_then(|v| v.to_str().ok()).and_then(parse_416_total) {
            return Ok(Probe { total: Some(n), range_ok: n > 0, range_conclusive: true, filename,
                content_type: ct, status, final_url, validator, attachment,
                digest_sha256: digest.0, digest_source: digest.1, content_encoding: encoding });
        }
    }
    Err(format!("{}可以复制链接到浏览器确认能下，再手动粘贴添加。", http_status_message(status)))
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

fn friendly_http_error(e: &ureq::Error) -> String { friendly_error_text(&e.to_string()) }
fn friendly_error_text(raw_in: &str) -> String {
    // 日志/报错脱敏：链接可能带一次性 token，不原样带出
    let raw = raw_in.to_string();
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
    if s.contains("invalid proxy url") {
        "代理地址格式不对，要像 http://127.0.0.1:7890 或 socks5h://127.0.0.1:1080。没有改成直连，去设置里改对代理再试。".into()
    } else if s.contains("lookup") || s.contains("No address") || s.contains("Name or service not known")
        || s.contains("failed to lookup") || s.contains("nodename") || s.contains("host not found") {
        "域名解析失败，这个地址查不到。可能是开着魔法时 DNS 被拦，或链接域名写错了。可以关魔法再试，或复制链接到浏览器确认。".into()
    } else if s.contains("CONNECT proxy failed") || s.contains("407") {
        // CONNECT 隧道被代理拒：是代理认证/代理不通，不是目标站拒绝
        "经代理连接失败（CONNECT/407），代理要求认证或代理不通。检查设置里的代理地址与用户名密码，或关掉代理再试。".into()
    } else if s.contains("451") {
        "因法律原因不可用（451），已停止且不会自动重试。换个链接或来源再试。".into()
    } else if s.contains("403") {
        "服务器拒绝访问（403），可能需要登录或链接已过期。可以先在浏览器里登录，再复制链接手动添加。".into()
    } else if s.contains("404") {
        "文件不存在（404），链接可能已失效。".into()
    } else if s.contains("timed out") || s.contains("timeout") {
        "连接超时，网络或服务器太慢，已自动重试仍失败。可以稍后再试。".into()
    } else if s.contains("Connection refused") || s.contains("connection refused") {
        "连接被拒绝，服务器没开这个端口或地址写错了。可以复制链接到浏览器确认。".into()
    } else if s.contains("invalid HTTP version") || s.contains("http parse fail") {
        "服务器返回的不是正常下载响应（可能被网络拦截或地址指向的不是文件服务）。可以关魔法再试，或复制链接到浏览器确认。".into()
    } else if s.contains("Connection reset") || s.contains("connection reset")
        || s.contains("Broken pipe") || s.contains("broken pipe") {
        "连接中途被断开，网络不稳定。已自动重试仍失败，可以稍后再试。".into()
    } else if s.to_ascii_lowercase().contains("certificate") || s.contains("TLS") || s.contains("tls") {
        "安全连接（TLS）校验失败，服务器证书有问题或被网络拦截。可以关魔法再试，或复制链接到浏览器确认。".into()
    } else {
        format!("下载失败：{s}。可以复制链接到浏览器确认能下，再手动粘贴添加。")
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
    // v0.2.20 智能探测天花板 16→32：smart 从保底 8 逐步加连接探站点
    // 并发上限（看速度增益），探到增益消失停、撞 429/503 立刻减半并按
    // 域名记住上限冷却 24 小时，不反复试探惹毛站点（见 smart_next_allowed
    // 与 429 处理）。手动线程仍按用户设的。
    if settings.threads_auto { 32 } else { settings.threads.clamp(1, 128) }
}
fn smart_next_allowed(allowed: usize, floor: usize, cap_eff: usize, retrying: bool, speed: f64, speed_ema: Option<f64>) -> usize {
    let cap = cap_eff.max(1);
    let floor = floor.min(cap).max(1);
    if retrying {
        return allowed.saturating_sub(1).max(1).min(cap);
    }
    // 温和探测（v0.2.20）：有增益才逐步加（每轮 +1/4，防探太狠触发
    // 站点限流把速度打到超级慢）；增益消失（平台期）停在当前档不再试探；
    // 掉速明显回退一档（-1/4）留余量。429/503 另有立刻减半+域名记忆冷却。
    let next = if speed > 0.0 && speed_ema.map(|p| speed > p * 1.02).unwrap_or(true) {
        allowed + (allowed / 4).max(1)
    } else if speed_ema.map(|p| speed < p * 0.85).unwrap_or(false) && allowed > floor {
        allowed - (allowed / 4).max(1)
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
            // v0.2.20 段数与线程解绑：段数按最大分（线程上限的 2 倍、封顶
            // 64、且不超过大小/256KB），连接数由温和探测逐步放行到站点
            // 能承受的最高档——段先切够，连接探到哪用哪，不被段数卡住，
            // 也不一上来开满连接惹限流。
            (threads * 2).min(64).min((total / (256 * 1024)).max(1) as usize)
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
    #[serde(default)]
    version: u64,
    #[serde(default)]
    task_id: u64,
    #[serde(default)]
    target_name: String,
    url: String,
    total: u64,
    segments: Vec<(u64, u64, u64)>, // start, end, done
    #[serde(default)]
    validator_value: Option<String>, // 与 .part 已存字节同源的校验器
    #[serde(default)]
    validator_is_etag: bool,
}

fn save_sidecar(task: &HttpTask) {
    let path = task.path.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(path) = path {
        let segs: Vec<(u64, u64, u64)> = task
            .segments
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !s.duplicate_tail.load(Ordering::SeqCst) || s.tail_settled.load(Ordering::SeqCst))
            .map(|s| (s.start, s.end.load(Ordering::SeqCst), s.done.load(Ordering::SeqCst)))
            .collect();
        let validator = task.validator.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let sc = Sidecar { version: 1, task_id: task.id, target_name: task.name.lock().unwrap_or_else(|e| e.into_inner()).clone(), url: task.url.clone(), total: task.total.load(Ordering::SeqCst), segments: segs,
            validator_value: validator.as_ref().map(|v| v.value.clone()),
            validator_is_etag: validator.as_ref().map(|v| v.is_etag).unwrap_or(false) };
        if let Ok(t) = serde_json::to_string(&sc) {
            // 内容没变不写：重试停滞/等连接时 saver 每 2 秒照样 fsync 是白耗闪存。
            // 按 sidecar 路径记上次文本；完成删 sidecar 前 saver 已停，不会误跳过重建。
            static LAST: OnceLock<Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
            let file = task.sidecar_file(&path);
            let key = file.to_string_lossy().into_owned();
            let mut last = LAST.get_or_init(|| Mutex::new(std::collections::HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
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
    pub note: String,
    pub tags: Vec<String>,
    pub desired_name: Option<String>,
    pub filename: Option<String>, // 外部指定文件名优先
    pub incognito: bool,
    pub auto_unzip: bool,
    pub backup_urls: Vec<String>,
    pub only_files: Vec<usize>,
    pub task_trackers: Vec<String>,
    pub torrent_bytes: Option<Vec<u8>>, // .torrent 原始字节直喂（不落日志）
    pub torrent_source: String,
    pub template_id: String,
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
pub fn add_http_opts(url: String, headers: Vec<(String, String)>, mut opts: AddOptions) -> u64 {
    // 入口规范化：中文域名/路径在此转成可请求形态，存任务的就是规范形；
    // 外部头在此剔除保留头，存进去的就干净
    let url = normalize_http_url(&url);
    let headers = sanitize_external_headers(&headers);
    opts.backup_urls = opts.backup_urls.iter().map(|u| normalize_http_url(u)).collect();
    let app = app();
    let id = alloc_task_id();
    let scheduled = opts.is_scheduled();
    let settings = current_settings();
    let name = filename_from(&url, &ureq::http::HeaderMap::new());
    let category = settings.match_category(&name).name;
    let task = Arc::new(HttpTask {
        id,
        name: Mutex::new(name),
        url: url.clone(),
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
        conn_cap_at: AtomicU64::new(0),
        cap_source: Mutex::new("none".into()),
        http_403_count: AtomicUsize::new(0),
        http_429_count: AtomicUsize::new(0),
        http_503_count: AtomicUsize::new(0),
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
        meta: meta_from_opts(&opts),
        retry_after_until: AtomicU64::new(0),
        retry_after_manual: AtomicBool::new(false),
        link_expires_at: AtomicU64::new(link_expires_at(&url)),
        hash_source: Mutex::new(if opts.expected_sha256.is_some() { "user".into() } else { String::new() }),
        fingerprint_size: AtomicU64::new(0),
        fingerprint_mtime: AtomicU64::new(0),
        integrity_status: Mutex::new(String::new()),
        delivery_state: Mutex::new(String::new()),
        delivery_final: Mutex::new(None),
        backup_urls: Mutex::new(opts.backup_urls.clone()),
        speed_ema: Mutex::new((Instant::now(), 0, 0.0)),
        host_gate_wait_ms: AtomicU64::new(0),
            active_url: Mutex::new(String::new()),
            mirror_used: Mutex::new(String::new()),
            mirror_tried: Mutex::new(Vec::new()),
            hash_progress: AtomicU64::new(0),
            stream_hasher: Mutex::new(None),
            stream_hash_failed: AtomicBool::new(false),
    });
    app.tasks.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::new(TaskEntry { id, kind: TaskKind::Http(task.clone()) }));
    save_tasks();
    if !scheduled {
        spawn_http(task);
    }
    id
}

/// 直链已完成任务的文件是否还算数（B8 查重）：文件在，且总长已知时
/// 大小必须对得上——被截断/替换成同名空文件不算下过，允许重下。
fn http_done_file_ok(path: Option<&Path>, total: u64) -> bool {
    match path {
        Some(p) => std::fs::metadata(p)
            .map(|m| m.is_file() && (total == 0 || m.len() == total))
            .unwrap_or(false),
        None => false,
    }
}
/// 种子已完成任务的文件是否还算数（B8）：落盘路径（单文件或目录）
/// 必须还在；旧版恒 true，文件删了也永远报“已经下过了”。
fn torrent_done_file_ok(path: Option<&str>) -> bool {
    path.map(|p| !p.trim().is_empty() && Path::new(p).exists()).unwrap_or(false)
}
/// 同链接已有任务是否拦截新建（B8）：下载中/排队/定时/暂停都拦
/// （暂停的回传已有 id 让界面给“继续原任务”出口）；已完成且文件
/// 还在拦；报错的放行（允许重下），已完成但文件没了放行。
fn dup_blocks(state: TaskState, file_ok: bool) -> bool {
    match state {
        TaskState::Downloading | TaskState::Probing | TaskState::Queued
        | TaskState::Scheduled | TaskState::Paused | TaskState::Unknown => true,
        TaskState::Done => file_ok,
        TaskState::Error => false,
    }
}
/// 统一建任务入口（界面添加/批量导入/剪贴板免打扰共用）：
/// 校验链接、真重复（同链接正在下/暂停中，或已下完文件还在）拒绝，
/// 其余照常建。拦截文案带已有任务 id，界面据此给继续/再下一份出口。
pub fn add_link(link: &str, headers: Vec<(String, String)>, mut opts: AddOptions) -> Result<u64, String> {
    let link = link.trim();
    // 模板展开快照（P2-39）：只收目录/分类/限速/延迟
    if !opts.template_id.is_empty() {
        if let Some(tpl) = current_settings().templates.iter().find(|t| t.id == opts.template_id).cloned() {
            if opts.save_dir.is_none() && !tpl.save_dir.is_empty() { opts.save_dir = Some(tpl.save_dir.clone()); }
            if opts.speed_limit_kbps == 0 { opts.speed_limit_kbps = tpl.speed_limit_kbps; }
            if opts.scheduled_at == 0 && tpl.delay_mins > 0 {
                opts.scheduled_at = now_unix() + tpl.delay_mins * 60;
            }
        }
    }
    let lower_link = link.to_lowercase();
    if lower_link.starts_with("ftp://") || lower_link.starts_with("ftps://") || lower_link.starts_with("sftp://") {
        return Err("FTP/SFTP 链接当前版本还下不了（协议未接入），请用 http/https 直链或磁力。".into());
    }
    if lower_link.split(['?', '#']).next().map(|p| p.ends_with(".m3u8")).unwrap_or(false) {
        return Err("这是 HLS 流媒体播放列表（.m3u8），当前版本不支持流媒体下载。".into());
    }
    if let Some(h) = &opts.expected_sha256 {
        if normalize_expected_hash(h).is_none() {
            return Err("预期 SHA-256 格式不对（要 64 位十六进制），没有创建任务。".into());
        }
    }
    // 磁力先过拦截规范化（剥 so=/坏 btmh、纯 v2/截断 hash 当场中文拒），
    // 存任务的是规范形，引擎永远吃不到用户原文里的危险参数。
    let sanitized;
    let normalized_link;
    let link = if link.to_lowercase().starts_with("magnet:") {
        sanitized = sanitize_magnet(link)?;
        sanitized.as_str()
    } else {
        normalized_link = normalize_http_url(link);
        normalized_link.as_str()
    };
    if !valid_download_link(link) {
        return Err("这不是有效的下载链接（要 http/https 直链或带哈希的磁力链接），没有创建任务。".into());
    }
    let app = app();
    let dup = if opts.allow_duplicate { None } else { app.tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().find_map(|e| {
        let (url, state, file_ok) = match &e.kind {
            TaskKind::Http(t) => (t.url.as_str(), *t.state.lock().unwrap_or_else(|e| e.into_inner()),
                http_done_file_ok(t.path.lock().unwrap_or_else(|e| e.into_inner()).as_deref(),
                    t.total.load(Ordering::SeqCst))),
            TaskKind::Torrent(t) => (t.url.as_str(), *t.state.lock().unwrap_or_else(|e| e.into_inner()),
                torrent_done_file_ok(t.path.lock().unwrap_or_else(|e| e.into_inner()).as_deref())),
        };
        if link_dedup_key(url) == link_dedup_key(link) && dup_blocks(state, file_ok) {
            Some((e.id, state))
        } else { None }
    }) };
    if let Some((dup_id, st)) = dup {
        let msg = match st {
            TaskState::Done => format!("这个链接已经下过了（任务 {dup_id}），文件就在下载目录里，没有重复创建任务。想再下一份点「再下一份」，旧任务和旧文件都保留。"),
            TaskState::Paused | TaskState::Unknown => format!("这个链接已经有暂停中的任务（任务 {dup_id}），没有重复创建。点原任务「继续」就能接着下；想另下一份点「再下一份」。"),
            _ => format!("这个链接正在下载中（任务 {dup_id}），没有重复创建任务。"),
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
    app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|e| e.id != exclude_id).filter(|e| match &e.kind {
        TaskKind::Http(t) => t.running.load(Ordering::SeqCst),
        TaskKind::Torrent(t) => matches!(*t.state.lock().unwrap_or_else(|e| e.into_inner()), TaskState::Probing | TaskState::Downloading),
    }).count()
}

fn spawn_http(task: Arc<HttpTask>) {
    if task.running.load(Ordering::SeqCst) {
        return;
    }
    if *task.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Scheduled && task.scheduled_at.load(Ordering::SeqCst) > now_unix() {
        return;
    }
    // 同时下载任务数上限（直链+种子合计）：超出的排队等
    let limit = current_settings().max_concurrent;
    if active_download_count() >= limit {
        task.paused.store(false, Ordering::SeqCst);
        task.clock.stop();
        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Queued;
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
    let queued: Vec<Arc<TaskEntry>> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .filter(|e| match &e.kind {
            TaskKind::Http(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Queued,
            TaskKind::Torrent(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Queued,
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
    *task.pending_validator.lock().unwrap_or_else(|e| e.into_inner()) = observed;
    task.pending_total.store(new_total, Ordering::SeqCst);
    eprintln!("[BlankDown] 任务 {} 检出服务器文件已更新，停全部连接整份重下", task.id);
}

/// 响应校验器检查（206/200 写盘前必过）：不一致 = 换版，不写盘；
/// 还没字节时保存（与即将写入的字节同源）。返回 false 表示已检出换版、调用方停手。
fn check_response_validator(task: &HttpTask, headers: &ureq::http::HeaderMap, new_total: u64) -> bool {
    let observed = validator_from_response(headers);
    let decision = {
        let saved = task.validator.lock().unwrap_or_else(|e| e.into_inner());
        decide_validator(saved.as_ref(), observed.as_ref(),
                         task.downloaded.load(Ordering::SeqCst))
    };
    match decision {
        ValidatorDecision::Keep => true,
        ValidatorDecision::Capture => {
            *task.validator.lock().unwrap_or_else(|e| e.into_inner()) = observed;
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
        *task.pending_validator.lock().unwrap_or_else(|e| e.into_inner()) = None; // 不采用新校验器，旧字节与旧校验器仍配对
        task.failed.store(true, Ordering::SeqCst);
        *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            "服务器文件又更新了，已停止下载，避免反复整份重下烧流量。确认链接没问题后点继续可重新下载。".into());
        eprintln!("[BlankDown] 任务 {} 文件第二次变化，停下报错", task.id);
        save_tasks();
        return false;
    }
    task.validator_restarts.fetch_add(1, Ordering::SeqCst);
    *task.validator.lock().unwrap_or_else(|e| e.into_inner()) = task.pending_validator.lock().unwrap_or_else(|e| e.into_inner()).take();
    let new_total = task.pending_total.swap(0, Ordering::SeqCst);
    task.total.store(new_total, Ordering::SeqCst);
    task.sequential_mode.store(true, Ordering::SeqCst); // 整份顺序下：带 If-Range 回 200 也可能是服务器不认 Range，顺序下两种都对
    task.range_mode.store(false, Ordering::SeqCst);
    *task.segments.lock().unwrap_or_else(|e| e.into_inner()) = vec![Arc::new(Segment::new(
        0, if new_total > 0 { new_total } else { u64::MAX }, 0))];
    task.segments_created.store(1, Ordering::SeqCst);
    task.downloaded.store(0, Ordering::SeqCst);
    task.conn_cap.store(1, Ordering::SeqCst);
    *task.cap_source.lock().unwrap_or_else(|e| e.into_inner()) = "sequential".into();
    task.allowed_workers.store(1, Ordering::SeqCst);
    task.clear_error();
    *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some("服务器文件已更新，已重新下载".into());
    // 旧字节全部作废：截断临时文件，绝不保留旧前缀拼接
    if let Ok(f) = std::fs::File::create(part) {
        if new_total > 0 {
            let _ = f.set_len(new_total);
        }
    }
    if let Some(path) = task.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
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
        let segs = task.segments.lock().unwrap_or_else(|e| e.into_inner());
        let mut prefix = segs.iter()
            .filter(|x| x.start == 0 && !x.duplicate_tail.load(Ordering::SeqCst))
            .map(|x| x.done.load(Ordering::SeqCst).min(x.end.load(Ordering::SeqCst)))
            .max().unwrap_or(0);
        if total > 0 {
            prefix = prefix.min(total);
        }
        prefix
    };
    *task.segments.lock().unwrap_or_else(|e| e.into_inner()) = vec![Arc::new(Segment::new(
        0, if total > 0 { total } else { u64::MAX }, prefix))];
    task.segments_created.store(1, Ordering::SeqCst);
    task.downloaded.store(prefix, Ordering::SeqCst);
    task.conn_cap.store(1, Ordering::SeqCst);
    *task.cap_source.lock().unwrap_or_else(|e| e.into_inner()) = "sequential".into();
    task.allowed_workers.store(1, Ordering::SeqCst);
    task.range_downgrade_pending.store(false, Ordering::SeqCst);
    task.clear_error();
    if total > 0 {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(part) {
            let _ = f.set_len(total);
        }
    }
    if let Some(path) = task.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        let _ = std::fs::remove_file(task.sidecar_file(&path));
    }
}

/// 哈希门禁（P0-10）：有预期哈希先验文件，对上才交付；对不上保留文件停下等用户。
fn hash_gate(task: &HttpTask, file: &Path) -> Result<bool, String> {
    // 边下边算已完成：直接用流式结果，不重读整文件（只认 .part，旧文件不冒充）
    let streamed = if !file.to_string_lossy().contains(".part") { None } else {
        let mut g = task.stream_hasher.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = g.as_mut() {
            let total = task.total.load(Ordering::SeqCst);
            if total > 0 { h.set_expected_total(total); }
            h.finish_hex()
        } else { None }
    };
    if let Some(hex) = streamed {
        task.hash_progress.store(task.total.load(Ordering::SeqCst), Ordering::SeqCst);
        let expected = task.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone();
        *task.hash_sha256.lock().unwrap_or_else(|e| e.into_inner()) = Some(hex.clone());
        return match expected {
            None => Ok(true),
            Some(exp) if exp == hex => Ok(true),
            Some(_) => Err("SHA-256 与预期不一致，已停下保留文件不交付。可能是下坏了或链接内容变了，确认后可整份重下。".into()),
        };
    }
    let expected = task.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(exp) = expected else { return Ok(true) };
    let hex = sha256_file(file).map_err(|e| format!("算哈希失败：{e}"))?;
    *task.hash_sha256.lock().unwrap_or_else(|e| e.into_inner()) = Some(hex.clone());
    if hex == exp { Ok(true) } else {
        *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "hash_mismatch".into();
        Err("SHA-256 与预期不一致，已停下保留文件不交付。可能是下坏了或链接内容变了，确认后可整份重下。".into())
    }
}
fn is_login_page_probe(p: &Probe) -> bool {
    // P0-17 矩阵：attachment 放行、真 .html 放行、大文件放行，其余 html 判登录页
    if p.attachment { return false; }
    if !p.content_type.to_lowercase().contains("text/html") { return false; }
    let name = p.filename.to_lowercase();
    if name.ends_with(".html") || name.ends_with(".htm") { return false; }
    if p.total.map(|t| t > 10 * 1024 * 1024).unwrap_or(false) { return false; }
    true
}
fn night_limit_now(settings: &Settings, now: u64) -> u64 {
    if settings.night_speed_limit_kbps == 0 || settings.night_start_min == settings.night_end_min {
        return 0;
    }
    let local_min = (((now as i64 + settings.tz_offset_mins * 60).rem_euclid(86400)) / 60) as u64;
    let (a, b) = (settings.night_start_min, settings.night_end_min);
    let inside = if a < b { local_min >= a && local_min < b } else { local_min >= a || local_min < b };
    if inside { settings.night_speed_limit_kbps } else { 0 }
}
static BOOST_ACTIVE_UNTIL: AtomicU64 = AtomicU64::new(0);
// HostGate（P1-7）：同域名跨任务连接总量 + FIFO 公平排队
struct HostGate { active: Mutex<std::collections::HashMap<String, usize>>,
    queue: Mutex<std::collections::HashMap<String, std::collections::VecDeque<u64>>> }
fn host_gate() -> &'static HostGate {
    static G: OnceLock<HostGate> = OnceLock::new();
    G.get_or_init(|| HostGate { active: Mutex::new(Default::default()), queue: Mutex::new(Default::default()) })
}
struct HostGateGuard { host: String }
impl Drop for HostGateGuard {
    fn drop(&mut self) {
        let mut a = host_gate().active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = a.get_mut(&self.host) { *n = n.saturating_sub(1); }
    }
}
fn host_gate_acquire(task: &HttpTask, limit: usize) -> Option<HostGateGuard> {
    let host = host_of(&task.active_url())?;
    static TICKET: AtomicU64 = AtomicU64::new(1);
    let ticket = TICKET.fetch_add(1, Ordering::SeqCst);
    {
        let mut q = host_gate().queue.lock().unwrap_or_else(|e| e.into_inner());
        q.entry(host.clone()).or_default().push_back(ticket);
    }
    let started = Instant::now();
    loop {
        if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst)
            || task.failed.load(Ordering::SeqCst) {
            let mut q = host_gate().queue.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(v) = q.get_mut(&host) { v.retain(|t| *t != ticket); }
            return None;
        }
        let front = host_gate().queue.lock().unwrap_or_else(|e| e.into_inner())
            .get(&host).and_then(|v| v.front().copied()) == Some(ticket);
        if front {
            let mut a = host_gate().active.lock().unwrap_or_else(|e| e.into_inner());
            let n = a.entry(host.clone()).or_insert(0);
            if *n < limit.max(1) {
                *n += 1;
                drop(a);
                let mut q = host_gate().queue.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(v) = q.get_mut(&host) { v.pop_front(); }
                task.host_gate_wait_ms.fetch_add(started.elapsed().as_millis() as u64, Ordering::SeqCst);
                return Some(HostGateGuard { host });
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
// ---------- v0.2.21 全局连接预算 + 镜像熔断 ----------
fn global_conn_budget() -> &'static Arc<conn_budget::ConnBudget> {
    static B: OnceLock<Arc<conn_budget::ConnBudget>> = OnceLock::new();
    B.get_or_init(|| Arc::new(conn_budget::ConnBudget::new(96)))
}
fn mirror_breaker() -> &'static Mutex<mirror::MirrorBreaker> {
    static B: OnceLock<Mutex<mirror::MirrorBreaker>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(mirror::MirrorBreaker::new()))
}
fn mirror_candidate_list(settings: &Settings, url: &str) -> Vec<String> {
    if !settings.mirror_enabled { return vec![url.to_string()]; }
    let mut rules = settings.mirror_rules.clone();
    if !settings.mirror_preset_enabled { rules.push_str("\n#preset:off"); }
    let breaker = mirror_breaker().lock().unwrap_or_else(|e| e.into_inner());
    mirror::candidates_avoiding_open(url, true, &rules, &breaker, mirror::now_secs())
}
/// 原站校验文件（哈希分级第三档）：试 <原链接>.sha256 与同目录 SHA256SUMS，
/// 解析出与文件名匹配的 64 位十六进制。只问原站，不问镜像。
fn fetch_origin_checksum(original_url: &str, filename: &str) -> Option<String> {
    let base = original_url.split(['?', '#']).next().unwrap_or(original_url);
    let dir = base.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
    let cands = [format!("{base}.sha256"), format!("{dir}/SHA256SUMS"), format!("{dir}/sha256sums.txt")];
    for u in cands {
        let Ok(resp) = call_with_family_fallback(&u, |ag| {
            ag.get(&u).header("User-Agent", UA_BROWSER)
                .header("Accept-Encoding", ACCEPT_ENCODING_IDENTITY).call()
        }) else { continue };
        if resp.status().as_u16() >= 400 { continue; }
        let mut resp = resp;
        let Ok(bytes) = resp.body_mut().with_config().limit(1024 * 1024).read_to_vec() else { continue };
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(hash) = parts.next() else { continue };
            if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) { continue; }
            let name = parts.next().unwrap_or("").trim_start_matches('*');
            if name.is_empty() || name.ends_with(filename) || filename.ends_with(name) {
                return Some(hash.to_ascii_lowercase());
            }
        }
    }
    None
}
/// 任务开下前选镜像：候选链镜像优先、Range 轻探测（probe 的 Range 0-0）
/// 通过才用，探不过记熔断换下一个，全部不行回原链接垫底。
/// 只在还没字节时选；续传已有字节不换源（防拼坏）。
fn select_mirror(task: &Arc<HttpTask>, settings: &Settings) {
    if !settings.mirror_enabled || task.downloaded.load(Ordering::SeqCst) > 0 { return; }
    if !task.mirror_used.lock().unwrap_or_else(|e| e.into_inner()).is_empty() { return; }
    let cands = mirror_candidate_list(settings, &task.url);
    if cands.len() <= 1 { return; }
    let tried = task.mirror_tried.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for cand in &cands[..cands.len() - 1] {
        if tried.contains(cand) { continue; }
        let headers: Vec<(String, String)> = task.headers.iter()
            .filter(|(k, _)| !is_sensitive_header(k)).cloned().collect();
        match probe(cand, &headers) {
            Ok(pr) if pr.status == 200 || pr.status == 206 => {
                if let Some(h) = host_of(cand) {
                    mirror_breaker().lock().unwrap_or_else(|e| e.into_inner()).record_success(&h);
                }
                *task.active_url.lock().unwrap_or_else(|e| e.into_inner()) = cand.clone();
                *task.mirror_used.lock().unwrap_or_else(|e| e.into_inner()) =
                    host_of(cand).unwrap_or_default();
                task.mirror_tried.lock().unwrap_or_else(|e| e.into_inner()).push(cand.clone());
                *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                    "已自动走镜像 {} 下载，原链接作兜底；文件会做完整性校验。", host_of(cand).unwrap_or_default()));
                return;
            }
            _ => {
                if let Some(h) = host_of(cand) {
                    mirror_breaker().lock().unwrap_or_else(|e| e.into_inner())
                        .record_failure(&h, mirror::now_secs());
                }
                task.mirror_tried.lock().unwrap_or_else(|e| e.into_inner()).push(cand.clone());
            }
        }
    }
    // 镜像全探不过：原链接垫底
    *task.active_url.lock().unwrap_or_else(|e| e.into_inner()) = task.url.clone();
}
/// 镜像源失败/哈希不符时换下一个候选整份重下；没有下一个返回 false。
/// 调用方负责重置段账本与 .part。
fn advance_mirror_candidate(task: &Arc<HttpTask>, settings: &Settings) -> bool {
    if !settings.mirror_enabled { return false; }
    let cur = task.active_url();
    if cur == task.url { return false; }
    if let Some(h) = host_of(&cur) {
        mirror_breaker().lock().unwrap_or_else(|e| e.into_inner())
            .record_failure(&h, mirror::now_secs());
    }
    let cands = mirror_candidate_list(settings, &task.url);
    let tried = task.mirror_tried.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for cand in &cands {
        if cand != &cur && !tried.contains(cand) {
            *task.active_url.lock().unwrap_or_else(|e| e.into_inner()) = cand.clone();
            *task.mirror_used.lock().unwrap_or_else(|e| e.into_inner()) =
                if cand == &task.url { String::new() } else { host_of(cand).unwrap_or_default() };
            task.mirror_tried.lock().unwrap_or_else(|e| e.into_inner()).push(cand.clone());
            *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                "镜像源不可用或校验不符，已自动换源重新下载。".into());
            return true;
        }
    }
    false
}
/// 核心速度采样（P1-9）：tick 驱动 EMA τ≈3s，轮询不偷采样点。
fn update_speed_samples() {
    let tasks = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for e in tasks {
        if let TaskKind::Http(t) = &e.kind {
            let dl = t.downloaded.load(Ordering::SeqCst);
            let mut g = t.speed_ema.lock().unwrap_or_else(|e| e.into_inner());
            let dt = g.0.elapsed().as_secs_f64();
            if dt >= 0.5 {
                let inst = dl.saturating_sub(g.1) as f64 / dt;
                let alpha = 1.0 - (-dt / 3.0f64).exp();
                g.2 = if g.2 == 0.0 { inst } else { g.2 + alpha * (inst - g.2) };
                if *t.state.lock().unwrap_or_else(|e| e.into_inner()) != TaskState::Downloading {
                    g.2 = 0.0;
                }
                g.0 = Instant::now(); g.1 = dl;
            }
        }
    }
}
// ---------- 自动解压一期（P2-17）：zip/tar/tar.gz/gz，防穿越/炸弹，rar 不做 ----------
fn safe_unzip_path(base: &Path, name: &str) -> Option<PathBuf> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.contains(':') && name.chars().nth(1) == Some(':') { return None; }
    let mut out = base.to_path_buf();
    for part in name.split('/') {
        match part { "" | "." => continue, ".." => return None, p => out.push(p) }
    }
    if out == base { None } else { Some(out) }
}
fn unzip_limits_ok(entries: usize, total_out: u64, archive_size: u64) -> Result<(), String> {
    if entries > 10000 { return Err("压缩包文件太多（超过 10000 个），没自动解压。".into()); }
    if total_out > 4 * 1024 * 1024 * 1024 { return Err("解压后太大（超过 4GB），没自动解压。".into()); }
    if archive_size > 0 && total_out > 100 * 1024 * 1024 && total_out / archive_size.max(1) > 100 {
        return Err("压缩比异常（疑似解压炸弹），没自动解压。".into());
    }
    Ok(())
}
fn extract_zip(data: &[u8], base: &Path) -> Result<usize, String> {
    // 找 EOCD
    if data.len() < 22 { return Err("不是有效的 zip 文件。".into()); }
    let mut eocd = None;
    for i in (0..=data.len() - 22).rev() {
        if &data[i..i + 4] == b"PK\x05\x06" { eocd = Some(i); break; }
    }
    let eocd = eocd.ok_or("不是有效的 zip 文件。")?;
    let count = u16::from_le_bytes(data[eocd + 10..eocd + 12].try_into().unwrap()) as usize;
    let cd_off = u32::from_le_bytes(data[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
    let mut entries = Vec::new();
    let mut total_out: u64 = 0;
    let mut pos = cd_off;
    for _ in 0..count {
        if pos + 46 > data.len() || &data[pos..pos + 4] != b"PK\x01\x02" { break; }
        let method = u16::from_le_bytes(data[pos + 10..pos + 12].try_into().unwrap());
        let comp = u32::from_le_bytes(data[pos + 20..pos + 24].try_into().unwrap()) as usize;
        let uncomp = u32::from_le_bytes(data[pos + 24..pos + 28].try_into().unwrap()) as u64;
        let nlen = u16::from_le_bytes(data[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let elen = u16::from_le_bytes(data[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let clen = u16::from_le_bytes(data[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let lho = u32::from_le_bytes(data[pos + 42..pos + 46].try_into().unwrap()) as usize;
        let name = String::from_utf8_lossy(&data[pos + 46..(pos + 46 + nlen).min(data.len())]).into_owned();
        total_out += uncomp;
        entries.push((name, method, comp, lho));
        pos += 46 + nlen + elen + clen;
    }
    unzip_limits_ok(entries.len(), total_out, data.len() as u64)?;
    let mut done = 0usize;
    for (name, method, comp, lho) in entries {
        if name.ends_with('/') { continue; }
        let Some(out_path) = safe_unzip_path(base, &name) else {
            return Err("压缩包里有越界路径，已拒绝自动解压。".into());
        };
        if lho + 30 > data.len() || &data[lho..lho + 4] != b"PK\x03\x04" { continue; }
        let ln = u16::from_le_bytes(data[lho + 26..lho + 28].try_into().unwrap()) as usize;
        let le = u16::from_le_bytes(data[lho + 28..lho + 30].try_into().unwrap()) as usize;
        let start = lho + 30 + ln + le;
        let end = (start + comp).min(data.len());
        if start > data.len() { continue; }
        let bytes: Vec<u8> = match method {
            0 => data[start..end].to_vec(),
            8 => {
                use std::io::Read as _;
                let mut d = flate2::read::DeflateDecoder::new(&data[start..end]);
                let mut v = Vec::new();
                d.read_to_end(&mut v).map_err(|e| format!("解压失败：{e}"))?;
                v
            }
            _ => continue,
        };
        if let Some(parent) = out_path.parent() { let _ = std::fs::create_dir_all(parent); }
        std::fs::write(&out_path, &bytes).map_err(|e| errno_message(&e))?;
        done += 1;
    }
    Ok(done)
}
fn extract_tar(data: &[u8], base: &Path) -> Result<usize, String> {
    let mut pos = 0usize; let mut done = 0usize; let mut total_out: u64 = 0; let mut entries = 0usize;
    while pos + 512 <= data.len() {
        let block = &data[pos..pos + 512];
        if block.iter().all(|b| *b == 0) { break; }
        let name = String::from_utf8_lossy(&block[0..100]).trim_end_matches('\0').to_string();
        let prefix = String::from_utf8_lossy(&block[345..500]).trim_end_matches('\0').to_string();
        let full = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        let size_str = String::from_utf8_lossy(&block[124..136]).trim().trim_end_matches('\0').to_string();
        let size = u64::from_str_radix(size_str.trim(), 8).unwrap_or(0);
        let typeflag = block[156];
        entries += 1; total_out += size;
        unzip_limits_ok(entries, total_out, data.len() as u64)?;
        let start = pos + 512;
        if (typeflag == b'0' || typeflag == 0) && size > 0 {
            let Some(out_path) = safe_unzip_path(base, &full) else {
                return Err("压缩包里有越界路径，已拒绝自动解压。".into());
            };
            {
                if let Some(parent) = out_path.parent() { let _ = std::fs::create_dir_all(parent); }
                let end = (start + size as usize).min(data.len());
                std::fs::write(&out_path, &data[start..end]).map_err(|e| errno_message(&e))?;
                done += 1;
            }
        }
        pos = start + ((size as usize + 511) / 512) * 512;
    }
    Ok(done)
}
fn auto_unzip_file(path: &Path) -> Result<usize, String> {
    let name = rough_name_of(path).to_lowercase();
    let data = std::fs::read(path).map_err(|e| errno_message(&e))?;
    let stem = name.trim_end_matches(".tar.gz").trim_end_matches(".tgz")
        .trim_end_matches(".zip").trim_end_matches(".tar").trim_end_matches(".gz").to_string();
    let base = path.parent().map(|d| d.join(&stem)).unwrap_or_else(|| PathBuf::from(&stem));
    std::fs::create_dir_all(&base).map_err(|e| errno_message(&e))?;
    if name.ends_with(".zip") {
        extract_zip(&data, &base)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        use std::io::Read as _;
        let mut d = flate2::read::GzDecoder::new(&data[..]);
        let mut tar = Vec::new();
        d.read_to_end(&mut tar).map_err(|e| format!("解压失败：{e}"))?;
        unzip_limits_ok(0, tar.len() as u64, data.len() as u64)?;
        extract_tar(&tar, &base)
    } else if name.ends_with(".tar") {
        extract_tar(&data, &base)
    } else if name.ends_with(".gz") {
        use std::io::Read as _;
        let mut d = flate2::read::GzDecoder::new(&data[..]);
        let mut v = Vec::new();
        d.read_to_end(&mut v).map_err(|e| format!("解压失败：{e}"))?;
        unzip_limits_ok(1, v.len() as u64, data.len() as u64)?;
        let out = base.join(&stem);
        std::fs::write(&out, &v).map_err(|e| errno_message(&e))?;
        Ok(1)
    } else {
        Err("这个格式不自动解压（只支持 zip/tar/tar.gz/gz）。".into())
    }
}
fn maybe_auto_unzip_http(task: &Arc<HttpTask>, path: &Path) {
    if !task.meta.auto_unzip && !current_settings().auto_unzip_default { return; }
    let task = task.clone(); let path = path.to_path_buf();
    std::thread::spawn(move || {
        match auto_unzip_file(&path) {
            Ok(n) => {
                *task.meta.unzip_state.lock().unwrap_or_else(|e| e.into_inner()) = format!("done:{n}");
                *task.notice.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("已自动解压 {n} 个文件。"));
            }
            Err(e) => {
                *task.meta.unzip_state.lock().unwrap_or_else(|e| e.into_inner()) = "error".into();
                *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
            }
        }
        save_tasks();
    });
}
fn reset_for_mirror_retry(task: &Arc<HttpTask>, part: &Path) {
    let _ = std::fs::File::create(part);
    *task.segments.lock().unwrap_or_else(|e| e.into_inner()) =
        vec![Arc::new(Segment::new(0, u64::MAX, 0))];
    task.segments_created.store(1, Ordering::SeqCst);
    task.downloaded.store(0, Ordering::SeqCst);
    task.total.store(0, Ordering::SeqCst);
    task.failed.store(false, Ordering::SeqCst);
    task.range_mode.store(false, Ordering::SeqCst);
    task.sequential_mode.store(false, Ordering::SeqCst);
    task.conn_cap.store(0, Ordering::SeqCst);
    *task.validator.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    task.stream_hash_failed.store(false, Ordering::SeqCst);
    *task.stream_hasher.lock().unwrap_or_else(|e| e.into_inner()) = None;
    task.hash_progress.store(0, Ordering::SeqCst);
}
fn run_http(task: &Arc<HttpTask>) {
    let app = app();
    let settings = app.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // 本次运行的分段模式/连接上限快照（详情页下发真实值）
    *task.segment_mode.lock().unwrap_or_else(|e| e.into_inner()) = settings.segment_mode.clone();
    task.threads_limit.store(effective_cap(&settings), Ordering::SeqCst);
    let initial_allowed = initial_allowed_workers(&settings.segment_mode, effective_cap(&settings));
    task.allowed_workers.store(initial_allowed.max(1), Ordering::SeqCst);
    if task.downloaded.load(Ordering::SeqCst) == 0 {
        select_mirror(task, &settings);
        // 边下边算：总长未知先按 MAX 喂，探测到总长后钉死（hash_gate 处）
        if !task.stream_hash_failed.load(Ordering::SeqCst) {
            *task.stream_hasher.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(hash_stream::StreamHasher::new(u64::MAX));
            task.hash_progress.store(0, Ordering::SeqCst);
        }
    }
    let resumed = task.path.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        && (!task.segments.lock().unwrap_or_else(|e| e.into_inner()).is_empty() || task.downloaded.load(Ordering::SeqCst) > 0);
    if !resumed {
        let rough_name = task.name.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let explicit = task.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let dir = settings.resolve_save_dir(&rough_name, explicit.as_deref());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("建不了下载文件夹：{e}"));
            *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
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
                match probe(&task.active_url(), &task.headers_for_active()) {
                    Ok(p) if p.total == Some(existing_len) => {
                        // 哈希门禁：有预期哈希先验旧文件，验不过改名真下，不假跳过
                        match hash_gate(task, &candidate) {
                            Ok(true) => {
                                task.total.store(existing_len, Ordering::SeqCst);
                                task.downloaded.store(existing_len, Ordering::SeqCst);
                                *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(candidate.clone());
                                *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some("文件已存在且大小一致，按设置跳过下载。".into());
                                mark_done_http(task);
                                maybe_hash_check(task, &candidate);
                                return;
                            }
                            _ => forced_path = Some(unique_path_for(&dir, &rough_name, &task.url, p.total)),
                        }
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
            *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.clone());
            *task.segments.lock().unwrap_or_else(|e| e.into_inner()) = vec![Arc::new(Segment::new(0, u64::MAX, 0))];
            task.segments_created.store(1, Ordering::SeqCst);
            let _ = std::fs::File::create(task.part_file(&path));
            let t2 = task.clone();
            let settings2 = settings.clone();
            std::thread::spawn(move || enrich_from_probe(&t2, settings2));
        }
    }
    *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Downloading;
    task.clear_error();
    let path = task.path.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap();
    // 旧版 .part 兼容：任务专属临时文件不在但旧的在，沿用旧的续传
    if task.part_override.lock().unwrap_or_else(|e| e.into_inner()).is_none()
        && !part_path_for(&path, task.id).exists() && part_path(&path).exists() {
        *task.part_override.lock().unwrap_or_else(|e| e.into_inner()) = Some(part_path(&path));
    }
    let part = task.part_file(&path);
    if resumed && !part.exists() && task.downloaded.load(Ordering::SeqCst) > 0 {
        // P0-22：临时文件不见了绝不静默清零重下，保留账本停下等定位/重下
        *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            "临时文件不见了（可能被清理或移动），已保留进度账本停下。可以在任务里定位临时文件，或选择整份重下。".into());
        *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "part_missing".into();
        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Paused;
        task.paused.store(true, Ordering::SeqCst);
        journal_append("part_missing", task.id, "");
        save_tasks();
        return;
    }
    // 事前空间检查（续传已知总长）：不够就暂停等清空间，不下到一半才爆
    if enospc_precheck(task, task.total.load(Ordering::SeqCst),
                       task.downloaded.load(Ordering::SeqCst), &part) {
        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Paused;
        return;
    }
    if task.segments.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        *task.segments.lock().unwrap_or_else(|e| e.into_inner()) = vec![Arc::new(Segment::new(0, u64::MAX, task.downloaded.load(Ordering::SeqCst)))];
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
        *task.cap_source.lock().unwrap_or_else(|e| e.into_inner()) = "sequential".into();
    } else if let Some(hc) = host_conn_cap(&settings, &task.active_url()) {
        task.conn_cap.store(hc.min(cap), Ordering::SeqCst);
        task.conn_cap_at.store(now_unix(), Ordering::SeqCst);
        *task.cap_source.lock().unwrap_or_else(|e| e.into_inner()) = "host_memory".into();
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
            let segs = task.segments.lock().unwrap_or_else(|e| e.into_inner());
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
            let retrying = task.error.lock().unwrap_or_else(|e| e.into_inner()).as_deref()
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
        // 连接上限试探恢复：403/429 压低的上限多半是瞬时估计（开魔法慢启动时
        // 正在收数据的连接只有 1-2 条），锁死不恢复会整份大文件只剩 1-2 段
        // （v0.2.15 真机+矩阵实测）。每 10 秒没再被压就试探涨，真超限会被
        // 下一次 403/429 重新压回并刷新计时。
        {
            let cc = task.conn_cap.load(Ordering::SeqCst);
            let at = task.conn_cap_at.load(Ordering::SeqCst);
            if cc > 0 && cc < cap && at > 0 && now_unix().saturating_sub(at) >= 10 {
                let next = (cc + (cc / 2).max(1)).min(cap);
                task.conn_cap.store(next, Ordering::SeqCst);
                task.conn_cap_at.store(now_unix(), Ordering::SeqCst);
                if allowed < next { allowed = next; task.allowed_workers.store(allowed, Ordering::SeqCst); }
            }
        }
        let cap_eff = match task.conn_cap.load(Ordering::SeqCst) {
            0 => cap,
            c => cap.min(c),
        };
        let budget_cap = conn_budget::effective_task_cap(
            settings.global_conn_limit, active_download_count().max(1), cap_eff.max(1));
        let desired = if !task.range_mode.load(Ordering::SeqCst) {
            1
        } else {
            match settings.segment_mode.as_str() {
                "max" => cap_eff,
                "fixed" => cap_eff.min(settings.fixed_segments),
                // 智能：放行数 + 1 个备用 worker 进场偷段/慢段救援（下完一段自动退出）
                _ => (allowed + 1).min(cap_eff),
            }.max(1).min(budget_cap.max(1))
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
        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Paused;
        return;
    }
    let total = task.total.load(Ordering::SeqCst);
    let downloaded = task.downloaded.load(Ordering::SeqCst);
    let all_segments_done = task.segments.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .filter(|s| !s.cancelled.load(Ordering::SeqCst))
        .all(|s| s.remaining() == 0);
    // 未知总大小时只有干净收尾（段 end 被设为已下量）才算完成，中断不误判；
    // 已知总长也要所有段真下完才算完成，防计数误差留洞就改名交付
    // 完成判定核实际数据（v0.2.20 批A）：账本说下完还不够，.part 实际
    // 长度必须够总长（断电零填充/截断时账本会撒谎）；不够就不交付、
    // 保留 .part 点继续续传补洞。
    let part_len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let part_ok = total == 0 || part_len >= total;
    let complete = !task.failed.load(Ordering::SeqCst) && all_segments_done
        && (total == 0 || downloaded >= total) && part_ok;
    if complete {
        let settings_now = current_settings();
        let mut final_path = path.clone();
        let mut skip_existing: Option<PathBuf> = None;
        let desired = task.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()).clone()
            .map(|n| sanitize_filename(&n)).filter(|n| !n.is_empty());
        if let Some(fname) = desired.or_else(|| task.final_name.lock().unwrap_or_else(|e| e.into_inner()).clone()) {
            if fname != rough_name_of(&path) {
                let explicit = task.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
                // 总长未知时拿 part 实际长度比已有文件，相等（且有预期哈希
                // 时哈希对上，见下方 hash_gate）才 skip，绝不凭同名删新副本
                match resolve_target(&dir, &fname, &task.url, skip_compare_total(tot, &part), if task.force_new_copy { "rename" } else { &settings_now.file_exists }) {
                    Target::Path(p) => final_path = p,
                    Target::Skip(p) => skip_existing = Some(p),
                }
                *task.name.lock().unwrap_or_else(|e| e.into_inner()) = fname.clone();
                *task.category.lock().unwrap_or_else(|e| e.into_inner()) = settings_now.match_category(&fname).name;
            }
        }
        if let Some(existing) = skip_existing {
            if !matches!(hash_gate(task, &existing), Ok(true)) {
                // 旧文件哈希不对：绝不删刚下好的新副本，改名交付新副本
                let dir = existing.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                final_path = unique_path_for(&dir, &rough_name_of(&existing), &task.url,
                    if total > 0 { Some(total) } else { None });
            } else {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(task.sidecar_file(&path));
            let len = std::fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
            task.total.store(len, Ordering::SeqCst);
            task.downloaded.store(len, Ordering::SeqCst);
            *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(existing.clone());
            *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some("文件已存在且大小一致，按设置跳过下载。".into());
            mark_done_http(task);
            maybe_hash_check(task, &existing);
            return;
            }
        }
        // 交付前把 .part 数据刷盘（v0.2.20 批A）：账本 fsync 而数据不刷，
        // 断电后零填充洞会被当已下字节。sync_data 只刷数据不刷元数据。
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&part) {
            let _ = f.sync_data();
        }
        // 哈希门禁：先验 .part，对上才交付；对不上保留 .part+sidecar 报错
        match hash_gate(task, &part) {
            Ok(true) => {}
            Ok(false) | Err(_) => {
                // 镜像哈希不符：换下一个候选（原链接垫底）整份重下，不交付坏文件
                if advance_mirror_candidate(task, &settings_now) {
                    reset_for_mirror_retry(task, &part);
                    run_http(task);
                    return;
                }
                let msg = "SHA-256 与预期不一致，已停下保留临时文件不交付。可能是下坏了或链接内容变了，确认后可整份重下。";
                *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.into());
                *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
                save_sidecar(task);
                save_tasks();
                return;
            }
        }
        // 交付 journal：prepared→finalize→delivered，崩溃可对账
        *task.delivery_state.lock().unwrap_or_else(|e| e.into_inner()) = "prepared".into();
        *task.delivery_final.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(final_path.to_string_lossy().into_owned());
        journal_append("delivery_prepared", task.id, &final_path.to_string_lossy());
        save_tasks();
        match finalize_part(task.id, &part, &final_path, &task.url,
            if total > 0 { Some(total) } else { None }, if task.force_new_copy { "rename" } else { &settings_now.file_exists }) {
            Ok(actual) => {
                let _ = std::fs::remove_file(task.sidecar_file(&path));
                *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(actual.clone());
                if let Some(d) = task.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    remember_last_save_dir(Path::new(d.trim()));
                }
                *task.delivery_state.lock().unwrap_or_else(|e| e.into_inner()) = "delivered".into();
                journal_append("delivery_delivered", task.id, &actual.to_string_lossy());
                release_target(task.id);
                mark_done_http(task);
                maybe_hash_check(task, &actual);
                maybe_auto_unzip_http(task, &actual);
            }
            Err(e) => {
                *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("下载完了但改名失败：{e}，文件在 {}", part.display()));
                *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
            }
        }
    } else if !task.mirror_used.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
        && advance_mirror_candidate(task, &current_settings()) {
        // 镜像源下载失败：自动换下一个候选/原链接整份重下
        reset_for_mirror_retry(task, &part);
        run_http(task);
        return;
    } else if task.error.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some("下载中断了，点继续可以断点续传。".into());
        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
    } else {
        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
    }
}

fn rough_name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 后台探测补全：不阻塞已开始的下载。确认支持 Range 时按分段模式切段。
fn enrich_from_probe(task: &Arc<HttpTask>, settings: Settings) {
    // 探测被 403/429/连接重置打断时结论未知，绝不能当「不支持 Range」单段下到底
    // （v0.2.15 大文件矩阵实测：首探撞 429 后 128MB 全程 1 段 1 连接）。
    // 退避重试几次，拿到实证结论（206 或 Range 回 200）才定性；真不支持只探一次。
    let mut attempt = 0u32;
    let p = loop {
        match probe(&task.active_url(), &task.headers_for_active()) {
            Ok(p) if p.range_conclusive || attempt >= 4 => break p,
            Ok(_) | Err(_) if attempt >= 4 => return,
            _ => {
                attempt += 1;
                std::thread::sleep(Duration::from_secs(2u64 << attempt.min(3)));
                if task.cancelled.load(Ordering::SeqCst)
                    || task.sequential_mode.load(Ordering::SeqCst) {
                    return;
                }
            }
        }
    };
    if task.cancelled.load(Ordering::SeqCst) {
        return;
    }
    // 探测校验器：还没字节时保存（与即将下的字节同源）；已有保存且不一致是换版证据，
    // 不默默覆盖，停全部 worker 整份重下。已有字节且没保存时不补存（来源不同等于没校验）。
    {
        let decision = {
            let saved = task.validator.lock().unwrap_or_else(|e| e.into_inner());
            decide_validator(saved.as_ref(), p.validator.as_ref(),
                             task.downloaded.load(Ordering::SeqCst))
        };
        match decision {
            ValidatorDecision::Capture => {
                *task.validator.lock().unwrap_or_else(|e| e.into_inner()) = p.validator.clone();
                save_tasks();
            }
            ValidatorDecision::Changed => {
                signal_file_changed(task, p.validator.clone(), p.total.unwrap_or(0));
                return;
            }
            ValidatorDecision::Keep => {}
        }
    }
    if is_login_page_probe(&p) && task.downloaded.load(Ordering::SeqCst) < 1024 * 1024 {
        *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            "链接返回的是登录网页、不是文件，已停下。先在浏览器登录，再复制真正的下载链接添加。".into());
        *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "login_page".into();
        task.failed.store(true, Ordering::SeqCst);
        task.paused.store(true, Ordering::SeqCst);
        save_tasks();
        return;
    }
    if let Some(digest) = &p.digest_sha256 {
        let mut exp = task.expected_sha256.lock().unwrap_or_else(|e| e.into_inner());
        if exp.is_none() {
            *exp = Some(digest.clone());
            *task.hash_source.lock().unwrap_or_else(|e| e.into_inner()) = p.digest_source.clone();
        }
    }
    // 哈希分级：手填 > GitHub digest > 原站校验文件 > 未校验（镜像下载时兜底）
    {
        let has_expected = task.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let mirror_used = !task.mirror_used.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        if !has_expected && mirror_used {
            if let Some(hex) = fetch_origin_checksum(&task.url, &p.filename) {
                let (chosen, source) = mirror::choose_hash_tier(None, None, Some(&hex));
                if let Some(c) = chosen {
                    *task.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
                    *task.hash_source.lock().unwrap_or_else(|e| e.into_inner()) = source.to_string();
                }
            } else {
                *task.hash_source.lock().unwrap_or_else(|e| e.into_inner()) =
                    mirror::HashTier::Unverified.source_name().to_string();
            }
        }
    }
    // 外部指定文件名优先（desired_name），探测名只作兜底
    let probe_name = task.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()).clone()
        .map(|n| sanitize_filename(&n)).filter(|n| !n.is_empty())
        .unwrap_or_else(|| p.filename.clone());
    *task.final_name.lock().unwrap_or_else(|e| e.into_inner()) = Some(probe_name);
    if *task.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Downloading {
        *task.name.lock().unwrap_or_else(|e| e.into_inner()) = p.filename.clone();
    }
    if let Some(total) = p.total {
        task.total.store(total, Ordering::SeqCst);
    }
    // 探测发现服务器硬回压缩：直接按单连接规划，不先分段再降级
    if !p.content_encoding.is_empty() {
        task.sequential_mode.store(true, Ordering::SeqCst);
        task.range_mode.store(false, Ordering::SeqCst);
        *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
            "服务器强制用 {} 压缩传输，已改单连接顺序下载，不会下坏。", p.content_encoding));
    }
    // 事前空间检查（探测拿到总长后）：不够暂停等清空间
    if let (Some(total), Some(path)) = (p.total,
        task.path.lock().unwrap_or_else(|e| e.into_inner()).clone()) {
        if enospc_precheck(task, total, task.downloaded.load(Ordering::SeqCst),
                           &task.part_file(&path)) {
            return;
        }
    }
    // 测速选最快（可选开关）：后台并行测，不阻塞已开始的下载，后续连接用最快的
    if let Some(total) = p.total {
        if ua_speed_test_needed(&settings, host_of(&task.active_url()).as_deref(), total) {
            let url = task.active_url();
            let headers = task.headers.clone();
            std::thread::spawn(move || ua_speed_test_pick(&url, &headers));
        }
    }
    match (p.total, p.range_ok) {
        (Some(total), true) => {
            // 已降级单连接的任务绝不再切段（探测说支持 Range、实际分段回 200 的撒谎服务器）
            if task.sequential_mode.load(Ordering::SeqCst)
                || task.range_downgrade_pending.load(Ordering::SeqCst)
                || !p.content_encoding.is_empty() {
                return;
            }
            let n = initial_segments(total, effective_cap(&settings), &settings.segment_mode, settings.fixed_segments);
            if n > 1 {
                let mut segs = task.segments.lock().unwrap_or_else(|e| e.into_inner());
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
                        if let Some(path) = task.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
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
                *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                    "这个服务器不支持多段/断点续传（常见于网盘直链限速），只能单段下，慢是服务器限制，不是下载器的问题。".into(),
                );
            }
        }
    }
}

/// 有 sidecar 时的恢复路径：探测核对后按记录续下。返回 false 表示已报错停下。
fn resume_from_sidecar(task: &Arc<HttpTask>, settings: &Settings, dir: &Path) -> bool {
    let p = match probe(&task.active_url(), &task.headers_for_active()) {
        Ok(p) => p,
        Err(e) => {
            *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
            *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
            return false;
        }
    };
    *task.name.lock().unwrap_or_else(|e| e.into_inner()) = p.filename.clone();
    *task.final_name.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.filename.clone());
    let candidate = dir.join(&p.filename);
    let sidecar_file = [sidecar_path_for(&candidate, task.id), sidecar_path(&candidate)]
        .into_iter().find(|f| f.exists());
    let part_file = [part_path_for(&candidate, task.id), part_path(&candidate)]
        .into_iter().find(|f| f.exists());
    if let (Some(total), Some(sidecar_file), Some(part_file)) = (p.total, sidecar_file.clone(), part_file.clone()) {
        // parse 校验回落 .bak：主 sidecar 损坏但非空时也要用备份账本，
        // 不能只判非空就拿坏文本解析、失败后整份丢弃断点。
        if let Some(sc) = parse_with_bak::<Sidecar>(&sidecar_file) {
            // sidecar 校验器与 .part 字节同源：先装回任务，再与探测比对
            let sc_validator = sc.validator_value.clone().map(|value| Validator {
                value, is_etag: sc.validator_is_etag });
            if let Some(sv) = &sc_validator {
                *task.validator.lock().unwrap_or_else(|e| e.into_inner()) = Some(sv.clone());
            }
            let validator_changed = decide_validator(
                sc_validator.as_ref(), p.validator.as_ref(), 1) == ValidatorDecision::Changed;
            if validator_changed {
                // 同大小换版：旧 .part 全部作废，下面按新任务整份下，留可见提示
                *task.validator.lock().unwrap_or_else(|e| e.into_inner()) = p.validator.clone();
                task.validator_restarts.store(1, Ordering::SeqCst);
                *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some("服务器文件已更新，已重新下载".into());
                eprintln!("[BlankDown] 任务 {} 恢复时检出服务器文件已更新，整份重下", task.id);
            } else if sc.url == task.url && sc.total == total {
                task.total.store(total, Ordering::SeqCst);
                // 账本验真（P1-18）：sidecar 段校验修复；与任务账本冲突取保守（done 小者）
                let cleaned = sanitize_segments(total, &sc.segments).unwrap_or_default();
                let task_segs: Vec<(u64,u64,u64)> = task.segments.lock().unwrap_or_else(|e| e.into_inner())
                    .iter().map(|x| (x.start, x.end.load(Ordering::SeqCst), x.done.load(Ordering::SeqCst))).collect();
                let conservative: Vec<(u64,u64,u64)> = if task_segs.is_empty() { cleaned } else {
                    cleaned.iter().map(|&(a,b,d)| {
                        let other = task_segs.iter().find(|x| x.0 == a).map(|x| x.2).unwrap_or(d);
                        (a, b, d.min(other))
                    }).collect()
                };
                let segs: Vec<Arc<Segment>> = conservative.iter()
                    .map(|&(start, end, done)| Arc::new(Segment::new(start, end, done)))
                    .collect();
                task.downloaded.store(segs.iter().map(|s| s.done.load(Ordering::SeqCst)).sum(), Ordering::SeqCst);
                task.segments_created.store(segs.len(), Ordering::SeqCst);
                *task.segments.lock().unwrap_or_else(|e| e.into_inner()) = segs;
                *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(candidate);
                *task.part_override.lock().unwrap_or_else(|e| e.into_inner()) = Some(part_file);
                *task.sidecar_override.lock().unwrap_or_else(|e| e.into_inner()) = Some(sidecar_file);
                task.range_mode.store(true, Ordering::SeqCst);
                return true;
            }
        }
    }
    // 记录对不上：当新任务乐观开下（文件已存在三档照样生效）
    let path = match resolve_target(dir, &p.filename, &task.url, p.total, &settings.file_exists) {
        Target::Path(pth) => pth,
        Target::Skip(existing) => {
            if !matches!(hash_gate(task, &existing), Ok(true)) {
                // 旧文件哈希不对：不跳过，改名真下
                let pth = unique_path_for(dir, &p.filename, &task.url, p.total);
                *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(pth.clone());
                *task.segments.lock().unwrap_or_else(|e| e.into_inner()) =
                    vec![Arc::new(Segment::new(0, p.total.unwrap_or(u64::MAX), 0))];
                let _ = std::fs::File::create(task.part_file(&pth));
                return true;
            }
            let len = std::fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
            task.total.store(len, Ordering::SeqCst);
            task.downloaded.store(len, Ordering::SeqCst);
            *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(existing.clone());
            *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some("文件已存在且大小一致，按设置跳过下载。".into());
            mark_done_http(task);
            maybe_hash_check(task, &existing);
            return false;
        }
    };
    if let Some(total) = p.total {
        task.total.store(total, Ordering::SeqCst);
    }
    *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.clone());
    *task.segments.lock().unwrap_or_else(|e| e.into_inner()) = vec![Arc::new(Segment::new(0, p.total.unwrap_or(u64::MAX), 0))];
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
    let mut segs = task.segments.lock().unwrap_or_else(|e| e.into_inner());
    for s in segs.iter() {
        if s.remaining() > 0 && !s.active.load(Ordering::SeqCst)
            && !s.cancelled.load(Ordering::SeqCst)
        {
            // 慢连接刚被剔除的段短暂避开原 worker，让空闲连接优先接手
            if s.avoid_worker.load(Ordering::SeqCst) == worker_index {
                if let Some(until) = *s.avoid_until.lock().unwrap_or_else(|e| e.into_inner()) {
                    if Instant::now() < until {
                        continue;
                    }
                }
            }
            s.active.store(true, Ordering::SeqCst);
            return Some(s.clone());
        }
    }
    let mode = task.segment_mode.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
                    && d.duplicate_of.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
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
                    *dup.duplicate_of.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(&x));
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
        // 救援相对判定用 EWMA（抗瞬时抖动），还没攒出 EWMA 的段用窗口均速
        let seg_rate = |x: &Segment| {
            let e = x.ewma_bps.load(Ordering::SeqCst);
            if e > 0 { e } else { x.rate_bps.load(Ordering::SeqCst) }
        };
        let rates: Vec<u64> = segs.iter()
            .filter(|x| x.active.load(Ordering::SeqCst) && x.remaining() > min_split)
            .map(|x| seg_rate(x)).filter(|r| *r > 0).collect();
        let median = median_u64(rates);
        let mut rescue: Option<Arc<Segment>> = None;
        let mut worst_eta = 0.0f64;
        for x in segs.iter() {
            if !x.active.load(Ordering::SeqCst) || x.end.load(Ordering::SeqCst) == u64::MAX { continue; }
            if x.duplicate_tail.load(Ordering::SeqCst) && !x.tail_settled.load(Ordering::SeqCst) { continue; }
            let rem = x.remaining();
            if rem <= min_split { continue; }
            let rate = seg_rate(x);
            let since = x.last_rescue.lock().unwrap_or_else(|e| e.into_inner()).map(|t| t.elapsed().as_secs());
            if should_rescue(rate, median, rem, since) {
                let eta = rem as f64 / rate as f64;
                if eta > worst_eta { worst_eta = eta; rescue = Some(x.clone()); }
            }
        }
        if let Some(x) = rescue {
            let cur_end = x.end.load(Ordering::SeqCst);
            let pos = x.start + x.done.load(Ordering::SeqCst);
            // EWMA 比例拆：慢段留小份、新连接拿走大份，预计同时下完
            let split = ewma_split_point(pos, cur_end, seg_rate(&x), median);
            if split > pos && split < cur_end {
                x.end.store(split, Ordering::SeqCst);
                *x.last_rescue.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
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
        // 活跃段被偷时按 EWMA 比例切（新连接速度以活跃段 EWMA 中位数估）；
        // 未活跃/无数据回退对半（ewma_split_point 内处理）
        let own = s.ewma_bps.load(Ordering::SeqCst);
        let peer = median_u64(segs.iter()
            .filter(|x| x.active.load(Ordering::SeqCst))
            .map(|x| x.ewma_bps.load(Ordering::SeqCst)).filter(|r| *r > 0).collect());
        let split = ewma_split_point(pos, cur_end, own, peer);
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
    let orig = dup.duplicate_of.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|w| w.upgrade());
    let Some(orig) = orig else { return };
    let _guard = task.accounting.lock().unwrap_or_else(|e| e.into_inner());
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
    let segs = task.segments.lock().unwrap_or_else(|e| e.into_inner());
    for d in segs.iter() {
        if d.duplicate_tail.load(Ordering::SeqCst) && !d.tail_settled.load(Ordering::SeqCst)
            && d.duplicate_of.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|w| w.upgrade())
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
            *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("打不开临时文件：{e}"));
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
        if task.segment_mode.lock().unwrap_or_else(|e| e.into_inner()).as_str() == "smart"
            && task.range_mode.load(Ordering::SeqCst)
            && smart_worker_should_exit(index, task.allowed_workers.load(Ordering::SeqCst)) {
            return;
        }
        let seg = match claim_segment(task, index) {
            Some(s) => s,
            None => {
                let all_done = task.segments.lock().unwrap_or_else(|e| e.into_inner()).iter()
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
            task.segments.lock().unwrap_or_else(|e| e.into_inner()).retain(|s| !Arc::ptr_eq(s, &seg));
            continue;
        }
        if !ok {
            task.failed.store(true, Ordering::SeqCst);
            return;
        }
    }
}

/// 段重试本地退避：指数退避 interval × 2^(attempt-1)，封顶 60 秒；
/// 间隔设 0 本地立刻重试。实际等待还要与 Retry-After 取大
/// （effective_retry_wait_secs），服务器下限不因间隔设 0 而失效。
fn retry_delay_secs(interval_secs: u64, attempt: u32) -> u64 {
    if interval_secs == 0 { return 0; }
    interval_secs.saturating_mul(1u64 << attempt.saturating_sub(1).min(6)).min(60)
}
/// 按当前设置算本地退避（设置中途改了也跟上）。
fn local_retry_delay_secs(attempt: u32) -> u64 {
    let interval = app().settings.lock().unwrap_or_else(|e| e.into_inner()).retry_interval_secs;
    retry_delay_secs(interval, attempt)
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
/// 403 限连接要不要把域名上限落盘记 1 小时。起步慢启动时正在收数据的
/// 连接只有 1-2 条（其余还在连接路上），这时撞 403 记 cap=2 会连带
/// 一小时内的新任务全被压到 2 段（v0.2.15 清华镜像实测）。门槛：
/// receiving 低于保底一半且任务开下 <30 秒只退避+压本任务、不落盘；
/// receiving 达保底一半（保底 8 时 >=4）或已开下 >=30 秒才记。
fn forbidden_persist_allowed(receiving_others: usize, floor: usize, elapsed_secs: u64) -> bool {
    !(receiving_others.saturating_mul(2) < floor.max(1) && elapsed_secs < 30)
}
/// conn_cap 来源名（task_json 下发、日志判读）：状态码压低的记 http_xxx，
/// 起步读域名记忆记 host_memory、降级单连接记 sequential、无上限 none。
fn cap_source_for_status(status: u16) -> &'static str {
    match status {
        403 => "http_403",
        429 => "http_429",
        503 => "http_503",
        _ => "none",
    }
}
/// 解析 Retry-After 头：秒数与 HTTP-date 两种形式都认，不封顶——
/// 长等待靠三档分流处置（>60 挂起自动继续、>3600 等手动），
/// 不是靠把数值钳到 60 秒。返回值只是等待下限，实际等待取
/// max(本地退避, Retry-After)（effective_retry_wait_secs）。
fn retry_after_secs(headers: &ureq::http::HeaderMap) -> Option<u64> {
    headers.get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, now_unix()))
}
/// 可打断的重试等待：暂停/取消/降级单连接时立刻醒，不干等退避睡满。
/// 睡满实际等待（已取 max(本地退避, Retry-After)）+ 抖动。
/// 抖动只往后加，不会把等待压到 Retry-After 下限以下。
fn retry_sleep_wait(task: &HttpTask, wait_secs: u64, attempt: u32, jitter_seed: u64) {
    let jitter = if wait_secs > 0 { retry_jitter_ms(jitter_seed, attempt) } else { 0 };
    sleep_interruptible(task, Duration::from_secs(wait_secs) + Duration::from_millis(jitter));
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
    *task.last_progress.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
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
    let candidates = settings.ua_candidates(host_of(&task.active_url()).as_deref());
    let mut attempt: u32 = 0;        // 连续失败（决定退避间隔）
    let mut total_failures: u32 = 0; // 总失败（决定总上限）
    let mut ua_idx: usize = 0;
    let mut forbidden_retries: u32 = 0;   // 403 真拒绝已重试次数，上限 3
    let mut conn_limit_retries: u32 = 0;  // 403 限连接退避次数，不算失败
    let mut last_evict_check = Instant::now();
    let mut last_note_at: Option<Instant> = None; // 逐块记账节流（见写盘处）
    // 本轮失败的 Retry-After 下限（429/503/403/408 等带头时填）：
    // 实际等待 = max(本地指数退避, Retry-After)，再三档分流；
    // 服务器给小值不压短本地退避，本地退避也不短于服务器间隔。
    let mut retry_after: Option<u64> = None;
    let mut contradiction_416: u32 = 0; // 416 与总长矛盾只钳制重试一次
    macro_rules! fail_or_retry {
        ($msg:expr) => {{
            attempt += 1;
            total_failures += 1;
            ua_idx += 1;
            if attempt > max_retry || total_failures > max_total_failures {
                // 尾部抢占的重复段失败只放弃重复段，不拖垮整个任务
                if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                    task.failed.store(true, Ordering::SeqCst);
                    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some($msg);
                }
                return false;
            }
            *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{}，正在自动重试…", $msg));
            // 等待 = max(本地退避, Retry-After) 再三档分流（本地封顶 60，
            // 故 >60 挂起只会由 Retry-After 触发，与旧行为一致）。
            let wait = effective_retry_wait_secs(local_retry_delay_secs(attempt), retry_after.take());
            if retry_after_tier(wait) != RetryTier::Sleep {
                // P0-11 三档：>60 挂起不烧次数、落盘自动继续时刻；>3600 等手动
                attempt = attempt.saturating_sub(1);
                total_failures = total_failures.saturating_sub(1);
                task.retry_after_until.store(now_unix().saturating_add(wait), Ordering::SeqCst);
                task.retry_after_manual.store(retry_after_tier(wait) == RetryTier::Manual, Ordering::SeqCst);
                *task.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = "retry_after".into();
                *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(if wait > 3600 {
                    format!("服务器让等很久（约 {} 小时），已挂起。点继续可提前试。", wait / 3600)
                } else {
                    format!("服务器限流，已挂起约 {} 分钟后自动继续。", (wait + 59) / 60)
                });
                task.paused.store(true, Ordering::SeqCst);
                save_tasks();
                return true;
            }
            retry_sleep_wait(task, wait, attempt, seg.start ^ (worker_index as u64) << 32);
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
        let validator = if range_requested { task.validator.lock().unwrap_or_else(|e| e.into_inner()).clone() } else { None };
        let sent_if_range = validator.is_some();
        if range_requested && validator.is_none() && pos > 0 && !task.no_validator_logged.swap(true, Ordering::SeqCst) {
            eprintln!("[BlankDown] 任务 {} 本次续传无校验器（服务器没给强 ETag/Last-Modified），靠总长校验", task.id);
        }
        seg.reset_rate_window(); // 新连接单独测速，慢连接剔除只看这条连接
        // HostGate：同域名跨任务总量（域名记忆上限优先，否则智能探测天花板）
        let gate_limit = host_conn_cap(&settings, &task.active_url()).unwrap_or_else(|| effective_cap(&settings));
        let _host_guard = match host_gate_acquire(task, gate_limit) {
            Some(g) => g,
            None => return true,
        };
        // 全局连接总预算（v0.2.21）：所有任务连接总数封顶，防极端 1280 连接。
        // 等待期间暂停/取消/失败可退出；拿到才发请求，guard 随本轮请求释放。
        global_conn_budget().set_limit(settings.global_conn_limit);
        let _budget_guard = {
            let mut got = None;
            loop {
                if task.paused.load(Ordering::SeqCst) || task.cancelled.load(Ordering::SeqCst)
                    || task.failed.load(Ordering::SeqCst) { return true; }
                if let Some(g) = global_conn_budget().try_acquire_owned() { got = Some(g); break; }
                std::thread::sleep(Duration::from_millis(50));
            }
            got
        };
        // 手动跟重定向（A4）：跨 host 剥 Authorization/Cookie 等敏感头，
        // ureq 自动跟跳只剥 Authorization。连接被重置（VPN TUN 常见）时
        // 每跳仍换 IP 族重试，不再原地反复撞同一地址。
        let range_header = if range_requested {
            Some(if end == u64::MAX { format!("bytes={pos}-") } else { format!("bytes={}-{}", pos, end - 1) })
        } else { None };
        let if_range = if range_requested { validator.as_ref().map(|v| v.value.clone()) } else { None };
        let call_result = get_follow_redirects(&task.active_url(), &task.headers_for_active(), 10, |cur, active| {
            let cur = cur.to_string();
            let active = active.to_vec();
            call_with_family_fallback_r(&cur, None, 0, |ag| {
                let mut req = ag.get(&cur).header("User-Agent", ua.as_str()).header("Accept-Encoding", ACCEPT_ENCODING_IDENTITY);
                if let Some(r) = &range_header {
                    req = req.header("Range", r.as_str());
                    if let Some(v) = &if_range {
                        req = req.header("If-Range", v.as_str());
                    }
                }
                for (k, v) in &active {
                    if !is_reserved_header(k) {
                        req = req.header(k.as_str(), v.as_str());
                    }
                }
                req.call()
            })
        });
        let resp = match call_result {
            Ok((r, _final_url)) => r,
            Err(e) => {
                fail_or_retry!(e);
            }
        };
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        // 声明长度严格解析：重复不一致/非数字 = 定界不可信，拒绝写盘重试；
        // 与 Transfer-Encoding 并存时忽略 CL（TE 优先，见 content_length_header）
        let content_length: Option<u64> = match content_length_header(&headers) {
            Ok(cl) => cl,
            Err(why) => {
                fail_or_retry!(format!("服务器响应长度声明对不上（{why}），已拒绝写盘"));
            }
        };
        if status == 403 {
            task.http_403_count.fetch_add(1, Ordering::SeqCst);
            // 区分限连接与真拒绝：其他连接最近 3 秒还在收数据 = 服务器限连接数。
            // 刚开下时成功连接可能还没收到首字节，先等几轮再判，防误判真拒绝把任务打死。
            let mut receiving_others = 0usize;
            for round in 0..4 {
                let (receiving, other_active) = {
                    let segs = task.segments.lock().unwrap_or_else(|e| e.into_inner());
                    let receiving = segs.iter()
                        .filter(|x| !std::ptr::eq(&***x, seg)
                            && x.active.load(Ordering::SeqCst) && x.remaining() > 0
                            && x.last_bytes_at.lock().unwrap_or_else(|e| e.into_inner()).elapsed() < Duration::from_secs(3))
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
                // 正在收数据的连接数只是上限下界：开魔法慢启动时可能只有 1-2 条
                // 已收数据，其余还在连接路上，估计会偏低。所以只压本任务、每
                // 15 秒试探恢复 +1（调度循环），域名记录只记 1 小时不记 24 小时。
                let new_cap = if prev == 0 { cap } else { prev.min(cap) };
                task.conn_cap.store(new_cap, Ordering::SeqCst);
                task.conn_cap_at.store(now_unix(), Ordering::SeqCst);
                *task.cap_source.lock().unwrap_or_else(|e| e.into_inner()) = cap_source_for_status(403).into();
                let allowed = task.allowed_workers.load(Ordering::SeqCst).max(1);
                task.allowed_workers.store(allowed.min(new_cap), Ordering::SeqCst);
                // 起步低 receiving 的 403 不落盘（见 forbidden_persist_allowed），
                // 只压本任务+退避，试探恢复会把连接数爬回去，不连带新任务。
                let floor = smart_floor(effective_cap(&settings), 0);
                if forbidden_persist_allowed(receiving_others, floor, task.clock.elapsed_secs()) {
                    note_host_conn_cap_ttl(&task.active_url(), new_cap, 3600);
                }
                conn_limit_retries += 1;
                // 限连接退避也看 Retry-After：等待 = max(本地退避, RA)，
                // 再三档分流。旧版只睡本地 1–4 秒，服务器明说等多久都抢跑。
                let backoff_ms = (500u64 << conn_limit_retries.min(3)).min(4000);
                let wait_ms = effective_retry_wait_ms(backoff_ms, retry_after_secs(&headers));
                let wait = wait_ms.div_ceil(1000);
                if retry_after_tier(wait) != RetryTier::Sleep {
                    // >60 服务器明确让长等：整任务挂起（不占段睡死、也不让
                    // 其他连接继续撞限流），到期自动继续；>3600 等手动。
                    task.retry_after_until.store(now_unix().saturating_add(wait), Ordering::SeqCst);
                    task.retry_after_manual.store(retry_after_tier(wait) == RetryTier::Manual, Ordering::SeqCst);
                    *task.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = "retry_after".into();
                    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(if wait > 3600 {
                        format!("服务器限制连接数并让等很久（约 {} 小时），已挂起。点继续可提前试。", wait / 3600)
                    } else {
                        format!("服务器限制连接数，已挂起约 {} 分钟后自动继续。", (wait + 59) / 60)
                    });
                    task.paused.store(true, Ordering::SeqCst);
                    save_tasks();
                    return true;
                }
                if conn_limit_retries > 60 {
                    // 长时间抢不到连接名额：把段还回池子避开一阵，别无限锤服务器
                    seg.avoid_worker.store(worker_index, Ordering::SeqCst);
                    *seg.avoid_until.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + Duration::from_secs(5));
                    return true;
                }
                sleep_interruptible(task, Duration::from_millis(wait_ms));
                continue;
            }
            // 真拒绝（链接过期/需要登录）：换 UA 重试 3 次，仍 403 判真失败
            retry_after = retry_after_secs(&headers); // 403 也读 Retry-After（P0-11）
            forbidden_retries += 1;
            ua_idx += 1;
            if forbidden_retries > max_retry.min(3) {
                if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                    task.failed.store(true, Ordering::SeqCst);
                }
                *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                    "服务器拒绝访问（403），重试 3 次仍失败，链接可能已过期或需要登录。可以先在浏览器里登录，再复制链接手动添加。".into());
                return false;
            }
            *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some("服务器返回 403，正在自动重试…".into());
            // 等待 = max(本地退避, Retry-After) 再三档分流，与 fail_or_retry 一致：
            // RA 给小值不压短本地退避，>60 挂起、>3600 等手动。
            let wait = effective_retry_wait_secs(
                local_retry_delay_secs(forbidden_retries), retry_after.take());
            if retry_after_tier(wait) != RetryTier::Sleep {
                task.retry_after_until.store(now_unix().saturating_add(wait), Ordering::SeqCst);
                task.retry_after_manual.store(retry_after_tier(wait) == RetryTier::Manual, Ordering::SeqCst);
                *task.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = "retry_after".into();
                task.paused.store(true, Ordering::SeqCst);
                save_tasks();
                return true;
            }
            retry_sleep_wait(task, wait, forbidden_retries, seg.start ^ (worker_index as u64) << 32);
            continue;
        }
        if status == 416 {
            // 解析 bytes */N 三分处置，不再一律永久失败/一律当完成
            let server_total = headers.get("content-range")
                .and_then(|v| v.to_str().ok()).and_then(parse_416_total);
            let known = task.total.load(Ordering::SeqCst);
            match classify_416(pos, server_total) {
                Range416::Complete => {
                    let n = server_total.unwrap_or(pos);
                    if task.downloaded.load(Ordering::SeqCst) > n && n > 0 {
                        signal_file_changed(task, validator_from_response(&headers), n);
                        return true;
                    }
                    if seg.end.load(Ordering::SeqCst) > pos {
                        seg.end.store(pos, Ordering::SeqCst);
                    }
                    if known == 0 && n > 0 {
                        task.total.store(n, Ordering::SeqCst);
                    }
                    task.clear_error();
                    return true;
                }
                Range416::FileChanged(n) => {
                    // 文件变短/换版：整份重下，不拼旧字节
                    signal_file_changed(task, validator_from_response(&headers), n);
                    return true;
                }
                Range416::Contradiction(n) => {
                    if known > 0 && known != n {
                        signal_file_changed(task, validator_from_response(&headers), n);
                        return true;
                    }
                    contradiction_416 += 1;
                    if contradiction_416 > 1 {
                        if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                            task.failed.store(true, Ordering::SeqCst);
                            *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "http_416".into();
                            *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                                "服务器续传位置对不上（416），文件可能已换版。点继续可重新下载。".into());
                        }
                        return false;
                    }
                    // 钳到服务器现报总长、闭区间重试一次
                    if end > n {
                        seg.end.store(n, Ordering::SeqCst);
                    }
                    if known == 0 {
                        task.total.store(n, Ordering::SeqCst);
                    }
                    sleep_interruptible(task, Duration::from_millis(300));
                    continue;
                }
                Range416::Unknown => {
                    if known > 0 && pos >= known {
                        task.clear_error();
                        return true;
                    }
                    fail_or_retry!("服务器返回 416 但没给当前文件总长，续传位置对不上".to_string());
                }
            }
        }
        if status >= 400 {
            // B1 处置表：408/425/421 时机问题换新连接重试（读 Retry-After
            // 若有，不降并发不记上限）；451/407 不重试专文案报错（走下面
            // Permanent 分支，error_code 区分）；429/503 限流退避减半。
            if status_disposition(status) == StatusDisposition::RetryNewConnection {
                retry_after = retry_after_secs(&headers);
                fail_or_retry!(http_status_message(status));
            }
            if status == 407 {
                // 代理认证：方案只支持 Basic（ureq 带凭据首连即发），
                // NTLM/Negotiate 明确报不支持，不刷认证请求锁账号
                let schemes = proxy_auth_schemes(&headers);
                if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                    task.failed.store(true, Ordering::SeqCst);
                    *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) =
                        error_code_for_status(status).into();
                    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                        if !schemes.is_empty() && !schemes.iter().any(|x| x == "basic") {
                            format!("代理要求 {} 认证（407），当前只支持 Basic 代理认证。换个代理或改代理设置再试。",
                                schemes.join("/"))
                        } else {
                            http_status_message(status)
                        });
                }
                return false;
            }
            if status == 429 || status == 503 {
                if status == 429 {
                    task.http_429_count.fetch_add(1, Ordering::SeqCst);
                } else {
                    task.http_503_count.fetch_add(1, Ordering::SeqCst);
                }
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
                    task.conn_cap_at.store(now_unix(), Ordering::SeqCst);
                    *task.cap_source.lock().unwrap_or_else(|e| e.into_inner()) = cap_source_for_status(status).into();
                    note_host_conn_cap(&task.active_url(), cap);
                }
                // Retry-After（秒数/HTTP-date 都认）是等待下限：
                // fail_or_retry 取 max(本地指数退避, RA) 再三档分流
                // （>60 挂起自动继续、>1 小时等手动），没给 RA 只看本地退避。
                retry_after = retry_after_secs(&headers);
            }
            if classify_http_status(status) == HttpErrClass::Permanent || status == 401 {
                // 永久错误不白重试（P1-8）；451 法律阻断在此停下，
                // 已下分片与任务记录保留，不自动换代理/地区绕过
                if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                    task.failed.store(true, Ordering::SeqCst);
                    *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) =
                        error_code_for_status(status).into();
                    *task.error.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(http_status_message(status));
                }
                return false;
            }
            fail_or_retry!(format!("服务器返回 {status}，重试仍失败。链接可能过期，可复制链接手动重新添加"));
        }
        // Content-Encoding / multipart 闸门（写盘前必过）：
        // 我们只要 identity，服务器硬回压缩或多段打包时，压缩/打包字节
        // 绝不当文件写。分段遇上先降级单连接普通 GET 重试（无 Range
        // 服务器多半回 identity）；单连接下 gzip/deflate 流式解压兜底，
        // br/zstd 等解不了的明确报错停下，不下坏文件。
        let mut decode: Option<&'static str> = None;
        let mut expected_len: Option<u64> = None; // 206 区间长（短回/chunked 收满即停）
        if status == 200 || status == 206 {
            let ct = headers.get("content-type").and_then(|v| v.to_str().ok());
            if is_multipart_byteranges(ct) {
                if range_requested && !sequential {
                    *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                        "服务器把分段打包成 multipart 格式返回，已自动降级为单连接顺序下载，不会下坏。".into());
                    task.range_downgrade_pending.store(true, Ordering::SeqCst);
                    return true;
                }
                if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                    task.failed.store(true, Ordering::SeqCst);
                    *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) =
                        "multipart_byteranges".into();
                    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                        "服务器返回了多段打包格式（multipart/byteranges），不是文件本身，已拒绝写盘避免下坏。换个直链再试。".into());
                }
                return false;
            }
            let encodings = content_encodings(&headers);
            if !encodings.is_empty() {
                match decodable_encoding(&encodings) {
                    Some(enc) if status == 200 && !range_requested => {
                        decode = Some(enc);
                        // 解压只能顺序来：钉死单连接，探测回来也不许再切段
                        task.sequential_mode.store(true, Ordering::SeqCst);
                        task.range_mode.store(false, Ordering::SeqCst);
                        *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                            "服务器强制用 {enc} 压缩传输，已改单连接边下边解压，不会下坏。"));
                    }
                    _ if range_requested && !sequential => {
                        *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                            "服务器对分段请求回了 {} 压缩内容，已自动降级为单连接顺序下载，不会下坏。",
                            encodings.join(",")));
                        task.range_downgrade_pending.store(true, Ordering::SeqCst);
                        return true;
                    }
                    _ => {
                        if !seg.duplicate_tail.load(Ordering::SeqCst) || seg.tail_settled.load(Ordering::SeqCst) {
                            task.failed.store(true, Ordering::SeqCst);
                            *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) =
                                "content_encoding_unsupported".into();
                            *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                                "服务器强制用 {} 压缩传输，当前版本解不了这种编码，已拒绝写盘避免下坏文件。换个直链或稍后再试。",
                                encodings.join(",")));
                        }
                        return false;
                    }
                }
            }
        }
        // 解压时 Content-Length 是压缩长度，后续总长/完整性判定一律不用它
        let content_length = if decode.is_some() { None } else { content_length };
        // Range 响应校验：206 校验起止/总长/体长，不符不写盘判失败重试；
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
                    expected_len = cr.map(|(a, b, _)| b - a + 1);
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
            {
                let ct = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
                let name = task.name.lock().unwrap_or_else(|e| e.into_inner()).to_lowercase();
                if pos == 0 && ct.to_lowercase().contains("text/html") && !is_attachment(&headers)
                    && !name.ends_with(".html") && !name.ends_with(".htm")
                    && content_length.map(|cl| cl < 2 * 1024 * 1024).unwrap_or(false)
                    && task.downloaded.load(Ordering::SeqCst) == 0 {
                    task.failed.store(true, Ordering::SeqCst);
                    *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "login_page".into();
                    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                        "链接返回的是登录网页、不是文件，已停下。先在浏览器登录，再复制真正的下载链接添加。".into());
                    return false;
                }
            }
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
                // 三方对账：200 整文件长与已知总长对不上且已有字节 =
                // 换版证据，整份重下；不能按「不认 Range」保留旧前缀拼新版
                if let LengthReconcile::FileChanged(n) = reconcile_total(
                    total, content_length, task.downloaded.load(Ordering::SeqCst)) {
                    signal_file_changed(task, validator_from_response(&headers), n);
                    return true;
                }
                // 没带 If-Range 回 200 = 服务器不认 Range：降级单连接保留连续前缀
                *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                    "这个服务器不认分段请求（返回整文件），已自动降级为单连接顺序下载，不会下坏。".into());
                task.range_downgrade_pending.store(true, Ordering::SeqCst);
                return true;
            }
            if sequential {
                // 普通 GET 返回整文件：跳过已下的连续前缀，只写后面的部分。
                // 三方对账：还没字节时以本次响应长为准更新总长（探测撒谎
                // 不打死）；已有字节时总长变了 = 换版整份重下不拼前缀。
                let total = task.total.load(Ordering::SeqCst);
                match reconcile_total(total, content_length,
                                      task.downloaded.load(Ordering::SeqCst)) {
                    LengthReconcile::FileChanged(n) => {
                        signal_file_changed(task, validator_from_response(&headers), n);
                        return true;
                    }
                    LengthReconcile::UpdateTotal(n) => {
                        task.total.store(n, Ordering::SeqCst);
                        if pos == 0 && seg.end.load(Ordering::SeqCst) != u64::MAX {
                            seg.end.store(n, Ordering::SeqCst);
                        }
                    }
                    LengthReconcile::Keep => {}
                }
                if let Some(cl) = content_length {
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
        remember_ua_success(&task.active_url(), ua_key);
        // 读 body 放到线程+通道，主线程带空闲超时收：长时间没数据判定假死并重试。
        // gzip/deflate/br 在这里流式解压，写盘的永远是原文件字节；解压截断
        // 会以读错误暴露，不会干净收尾误判完成。
        let raw_reader = resp.into_body().into_reader();
        let mut reader: Box<dyn Read + Send> = decode_reader(decode, raw_reader);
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
            // 206 区间已收满（chunked 无 CL 时服务器可能还挂着连接）：收满即停，
            // 区间外的字节绝不写盘
            if expected_len.map(|e| received >= e).unwrap_or(false) {
                clean_eof = true;
                break;
            }
            // 慢连接剔除：每秒检查一次本连接近 10 秒均速 vs 全体中位数
            if last_evict_check.elapsed() >= Duration::from_secs(1)
                && range_mode && !sequential
                && !seg.duplicate_tail.load(Ordering::SeqCst) {
                last_evict_check = Instant::now();
                let (rate, span) = seg.window_rate();
                let rates: Vec<u64> = task.segments.lock().unwrap_or_else(|e| e.into_inner()).iter()
                    .filter(|x| x.active.load(Ordering::SeqCst) && x.remaining() > 0
                        && !x.duplicate_tail.load(Ordering::SeqCst))
                    .filter_map(|x| {
                        let (r, sp) = x.window_rate();
                        (r > 0 && sp >= 2.0).then_some(r)
                    })
                    .collect();
                if rates.len() >= 2 {
                    let median = median_u64(rates);
                    // 慢滴相对判定（EWMA < 中位 EWMA 的 1/5 且观察满 8 秒）
                    // 与原慢连接剔除（窗口均速 < 中位 1/4）任一成立即还段
                    let ewmas: Vec<u64> = task.segments.lock().unwrap_or_else(|e| e.into_inner()).iter()
                        .filter(|x| x.active.load(Ordering::SeqCst) && x.remaining() > 0
                            && !x.duplicate_tail.load(Ordering::SeqCst))
                        .map(|x| x.ewma_bps.load(Ordering::SeqCst)).filter(|r| *r > 0)
                        .collect();
                    let drip = ewmas.len() >= 2 && should_slow_drip(
                        seg.ewma_bps.load(Ordering::SeqCst), median_u64(ewmas),
                        seg.remaining(), span, seg.evict_count.load(Ordering::SeqCst));
                    let stalled = should_evict_stalled(rate, median, seg.remaining(),
                        last_data.elapsed().as_secs_f64(),
                        seg.evict_count.load(Ordering::SeqCst));
                    if stalled || drip || should_evict(rate, median, seg.remaining(), span,
                                    seg.evict_count.load(Ordering::SeqCst)) {
                        seg.evict_count.fetch_add(1, Ordering::SeqCst);
                        task.slow_evictions.fetch_add(1, Ordering::SeqCst);
                        seg.avoid_worker.store(worker_index, Ordering::SeqCst);
                        *seg.avoid_until.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Instant::now() + Duration::from_secs(2));
                        *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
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
                    let mut want = ((cur_end - cur_pos) as usize).min(data.len());
                    if let Some(exp) = expected_len {
                        want = want.min(exp.saturating_sub(received) as usize);
                    }
                    if want == 0 {
                        clean_eof = true;
                        break;
                    }
                    if let Err(e) = write_at(file, &data[..want], cur_pos) {
                        if e.raw_os_error() == Some(28) {
                            // 盘满：暂停（不是失败），同卷任务一并停，
                            // 清出空间点继续即可；绝不自动重试反复撞墙
                            handle_enospc(task);
                            return true;
                        }
                        task.failed.store(true, Ordering::SeqCst);
                        *task.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = "write_error".into();
                        *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(errno_message(&e));
                        return false;
                    }
                    // 边下边算增量哈希（重叠字节由 StreamHasher 去重）
                    if !task.stream_hash_failed.load(Ordering::SeqCst) {
                        let mut g = task.stream_hasher.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(h) = g.as_mut() {
                            match h.feed(cur_pos, &data[..want]) {
                                Ok(()) => task.hash_progress.store(h.watermark(), Ordering::SeqCst),
                                Err(_) => {
                                    task.stream_hash_failed.store(true, Ordering::SeqCst);
                                    *g = None;
                                }
                            }
                        }
                    }
                    // 记账封顶：段终点被拆分/尾部结算收缩后，超出新终点的字节
                    // 不重复计数（那部分由新段/重复段负责）；重复段字节结算时才记。
                    {
                        let _guard = task.accounting.lock().unwrap_or_else(|e| e.into_inner());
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
        // 206 短回（服务器钳制/单响应限长）：区间收满且干净收尾，
        // 不是失败——下一轮请求补剩余部分，不计失败次数
        if clean_eof && read_error.is_none()
            && expected_len.map(|e| received >= e).unwrap_or(false)
            && seg.remaining() > 0 {
            continue;
        }
        // 未知总大小的单段：只有干净收尾且字节数对得上 Content-Length 才算下完
        if !range_mode && task.total.load(Ordering::SeqCst) == 0 {
            // 实际 vs 声明对账：少了不算下完（提前 EOF），多了只认声明内
            let length_ok = !matches!(reconcile_actual(content_length, skipped + received),
                                      ActualLength::Short)
                || content_length == Some(0);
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
        } else if reconcile_actual(content_length, skipped + received) == ActualLength::Short {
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
fn hash_cache() -> &'static Mutex<hash_stream::HashCache> {
    static C: OnceLock<Mutex<hash_stream::HashCache>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(hash_stream::HashCache::new()))
}
/// 整文件 SHA-256：ring 硬件加速 + 结果缓存（指纹未变不重读）。
fn sha256_file(path: &Path) -> std::io::Result<String> {
    sha256_file_progress(path, |_, _| {})
}
fn sha256_file_progress(path: &Path, progress: impl FnMut(u64, u64)) -> std::io::Result<String> {
    if let Some(hex) = hash_cache().lock().unwrap_or_else(|e| e.into_inner()).get(path) {
        return Ok(hex);
    }
    let hex = hash_stream::sha256_file_fast(path, progress)?;
    let _ = hash_cache().lock().unwrap_or_else(|e| e.into_inner()).put(path, hex.clone());
    Ok(hex)
}
/// hash_check 开或给了预期哈希时下完自动算（后台线程）；算完对照预期，详情下发 hash_ok。
fn maybe_hash_check(task: &Arc<HttpTask>, path: &Path) {
    if !current_settings().hash_check && task.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        return;
    }
    compute_hash_async(task.clone(), path.to_path_buf());
}
fn compute_hash_async(task: Arc<HttpTask>, path: PathBuf) {
    std::thread::spawn(move || {
        let task_p = task.clone();
        if let Ok(hex) = sha256_file_progress(&path, move |done, _| {
            task_p.hash_progress.store(done, Ordering::SeqCst);
        }) {
            let expected = task.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(exp) = expected {
                if exp != hex {
                    *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                        "SHA-256 与预期不一致，文件可能下坏或链接内容变了，建议重新下载。".into());
                }
            }
            // 基准保护（P1-51）：已有基准且不一致不覆盖，标 changed
            let mut slot = task.hash_sha256.lock().unwrap_or_else(|e| e.into_inner());
            match slot.as_deref() {
                Some(old) if old != hex => {
                    *task.integrity_status.lock().unwrap_or_else(|e| e.into_inner()) = "changed".into();
                    *task.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                        "文件内容和完成时记录的哈希不一致，可能被改过。".into());
                }
                _ => { *slot = Some(hex); }
            }
            drop(slot);
            save_tasks();
        }
    });
}

// ---------- 种子/磁力（librqbit，借鉴 qBittorrent 的做种信息展示） ----------
// ---------- .torrent 元数据解析（P0-7）：private/announce/webseeds/meta version ----------
#[derive(Default, Clone)]
struct TorrentMeta {
    private: bool,
    announce: Vec<String>,
    announce_tiers: Vec<Vec<String>>, // BEP 12 tier 结构保留（压平只发生在喂引擎时）
    webseeds: Vec<String>,
    name: String,
    total: u64,
    files: Vec<(String, u64)>,
    meta_version: u64,
    has_pieces: bool,
    padding_bytes: u64, // BEP47 attr=p 填充总量（不进 files/total 展示口径）
}
fn bencode_parse(data: &[u8], pos: &mut usize, depth: usize) -> Option<BVal> {
    if depth > 32 { return None; }
    match *data.get(*pos)? {
        b'i' => {
            let end = data[*pos..].iter().position(|c| *c == b'e')? + *pos;
            let n: i64 = std::str::from_utf8(&data[*pos + 1..end]).ok()?.parse().ok()?;
            *pos = end + 1;
            Some(BVal::Int(n))
        }
        b'l' => {
            *pos += 1;
            let mut v = Vec::new();
            while data.get(*pos) != Some(&b'e') { v.push(bencode_parse(data, pos, depth + 1)?); }
            *pos += 1;
            Some(BVal::List(v))
        }
        b'd' => {
            *pos += 1;
            let mut v = Vec::new();
            while data.get(*pos) != Some(&b'e') {
                let k = match bencode_parse(data, pos, depth + 1)? {
                    BVal::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                    _ => return None,
                };
                let val = bencode_parse(data, pos, depth + 1)?;
                v.push((k, val));
            }
            *pos += 1;
            Some(BVal::Dict(v))
        }
        b'0'..=b'9' => {
            let colon = data[*pos..].iter().position(|c| *c == b':')? + *pos;
            let len: usize = std::str::from_utf8(&data[*pos..colon]).ok()?.parse().ok()?;
            let start = colon + 1;
            if start + len > data.len() { return None; }
            *pos = start + len;
            Some(BVal::Bytes(data[start..start + len].to_vec()))
        }
        _ => None,
    }
}
enum BVal { Int(i64), Bytes(Vec<u8>), List(Vec<BVal>), Dict(Vec<(String, BVal)>) }
impl BVal {
    fn get(&self, key: &str) -> Option<&BVal> {
        match self { BVal::Dict(d) => d.iter().find(|(k, _)| k == key).map(|(_, v)| v), _ => None }
    }
    fn as_str(&self) -> Option<String> {
        match self { BVal::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()), _ => None }
    }
    fn as_int(&self) -> Option<i64> { match self { BVal::Int(n) => Some(*n), _ => None } }
    fn as_list(&self) -> Option<&Vec<BVal>> { match self { BVal::List(l) => Some(l), _ => None } }
}
fn parse_torrent_meta(bytes: &[u8]) -> Option<TorrentMeta> {
    let mut pos = 0;
    let root = bencode_parse(bytes, &mut pos, 0)?;
    let info = root.get("info")?;
    let mut m = TorrentMeta::default();
    m.private = info.get("private").and_then(|v| v.as_int()).unwrap_or(0) != 0;
    m.meta_version = info.get("meta version").and_then(|v| v.as_int()).unwrap_or(1) as u64;
    m.has_pieces = info.get("pieces").is_some();
    m.name = info.get("name").and_then(|v| v.as_str()).unwrap_or_default();
    if let Some(a) = root.get("announce").and_then(|v| v.as_str()) { m.announce.push(a); }
    if let Some(list) = root.get("announce-list").and_then(|v| v.as_list()) {
        for tier in list {
            let mut tier_urls: Vec<String> = Vec::new();
            if let Some(urls) = tier.as_list() {
                for u in urls {
                    if let Some(u) = u.as_str() {
                        if !tier_urls.contains(&u) { tier_urls.push(u.clone()); }
                        if !m.announce.contains(&u) { m.announce.push(u); }
                    }
                }
            } else if let Some(u) = tier.as_str() {
                tier_urls.push(u.clone());
                if !m.announce.contains(&u) { m.announce.push(u); }
            }
            if !tier_urls.is_empty() {
                m.announce_tiers.push(tier_urls);
            }
        }
    }
    if m.announce_tiers.is_empty() && !m.announce.is_empty() {
        m.announce_tiers = m.announce.iter().map(|u| vec![u.clone()]).collect();
    }
    match root.get("url-list") {
        Some(BVal::Bytes(_)) => { if let Some(u) = root.get("url-list").and_then(|v| v.as_str()) { m.webseeds.push(u); } }
        Some(BVal::List(l)) => { for u in l { if let Some(u) = u.as_str() { m.webseeds.push(u); } } }
        _ => {}
    }
    if let Some(len) = info.get("length").and_then(|v| v.as_int()) {
        m.total = len.max(0) as u64;
        m.files.push((m.name.clone(), m.total));
    }
    if let Some(files) = info.get("files").and_then(|v| v.as_list()) {
        for f in files {
            let len = f.get("length").and_then(|v| v.as_int()).unwrap_or(0).max(0) as u64;
            // BEP47 padding（attr 含 p）：全零填充推 piece 边界，不落盘
            // 不展示、不计入文件数与总大小；引擎侧 librqbit 同样识别。
            // 无 attr 的 __padding__ 类不自动隐藏（怕误伤真文件）。
            let attr = f.get("attr").and_then(|v| v.as_str()).unwrap_or_default();
            if attr.contains('p') {
                m.padding_bytes += len;
                continue;
            }
            let path = f.get("path").and_then(|v| v.as_list())
                .map(|parts| parts.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("/"))
                .unwrap_or_default();
            m.total += len;
            m.files.push((path, len));
        }
    }
    Some(m)
}
/// 私有种子三关（B5）：private=1 或元数据未确认（磁力阶段）时
/// DHT / PEX / LSD / 全局 tracker / 全局 scrape 一律关，只用种子自带
/// announce。引擎侧 librqbit 8.1 本身对 private 关 DHT 与 PEX 收发、
/// 且无 LSD 实现；这里是应用层第二道闸（会话选择/scrape/展示口径），
/// 任一层漏了另一层兜。确认非 private 后才全开（DHT 仍受设置开关）。
#[derive(Clone, Copy, PartialEq, Debug)]
struct PrivateGate {
    dht: bool,
    pex: bool,
    lsd: bool,
    global_trackers: bool,
}
fn private_gate(private: bool, metadata_known: bool) -> PrivateGate {
    let open = !private && metadata_known;
    PrivateGate { dht: open, pex: open, lsd: false, global_trackers: open }
    // lsd 恒 false：librqbit 8.1 无 LSD 实现，展示口径如实报关，
    // 不假装局域网发现已开；将来引擎支持时 private 仍须强制关。
}
/// 磁力 tr= 带 passkey/authkey 等凭据 = 私有站嫌疑：元数据确认前就按
/// private 处置（进私有会话、关 DHT/全局 tracker），免得磁力阶段先把
/// infohash 泄给 DHT/公开 tracker，确认 private 时已经晚了。
/// 已知公共 tracker 主机（公开种子常用）：磁力 tr= 全是这些才按公开处置。
const PUBLIC_TRACKER_HOSTS: &[&str] = &[
    "tracker.opentrackr.org", "open.stealth.si", "exodus.desync.com",
    "tracker.torrent.eu.org", "open.demonii.com", "tracker.openbittorrent.com",
    "tracker.publicbt.com", "tracker.coppersurfer.tk", "tracker.zer0day.to",
    "tracker.leechers-paradise.org", "tracker.internetwarriors.net",
    "torrent.ubuntu.com", "tracker.moeking.me", "tracker.skynetcloud.site",
    "tracker.tamersunion.org", "open.tracker.cl", "tracker.qu.ax",
];
fn magnet_looks_private(magnet: &str) -> bool {
    // v0.2.20 批A：不只看 passkey——IP 白名单型私有站的 tr= 不带凭据，
    // 旧判定会让它先进带 DHT+公共 tracker 的公共会话泄 infohash，事后
    // 确认 private 也迁不回来。改：tr= 带凭据，或 tr= 主机不在已知公共
    // tracker 名单（私有站自家 tracker），一律按 private 嫌疑进私有会话；
    // 无 tr= 的纯 DHT 磁力按公开（私有种子几乎必带自家 tracker）。
    // 代价：带冷门公共 tracker 的公开磁力会进私有会话（关 DHT、只用
    // 自带 tracker），可能慢一些但不泄漏，安全优先。
    magnet.split('&').any(|kv| {
        let kv = kv.strip_prefix("magnet:?").unwrap_or(kv);
        kv.strip_prefix("tr=").map(|v| {
            let decoded = percent_decode(v);
            if url_has_secrets(&decoded) {
                return true;
            }
            match host_of(&decoded) {
                Some(h) => !PUBLIC_TRACKER_HOSTS.contains(&h.to_lowercase().as_str()),
                None => true,
            }
        }).unwrap_or(false)
    })
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum MagnetRoute { SuspectPrivate, ProbeIsolated, NoTrackerPublic }
fn magnet_route(magnet: &str) -> MagnetRoute {
    let has_tr = magnet.split('&').any(|kv| {
        kv.strip_prefix("magnet:?").unwrap_or(kv).starts_with("tr=")
    });
    if !has_tr { return MagnetRoute::NoTrackerPublic; }
    if magnet_looks_private(magnet) { MagnetRoute::SuspectPrivate }
    else { MagnetRoute::ProbeIsolated }
}
const MAGNET_PROBE_TIMEOUT: Duration = Duration::from_secs(180);
/// 带公共 tr= 的磁力隔离取元数据（v0.2.21）：在私有会话（关 DHT、空全局
/// tracker）里 list_only，只向磁力自带 tr= 宣告，拿到 info.private 再分流。
/// Ok(None)=被暂停/删除/代次过期放弃；Err=超时或引擎错误，调用方报错停下，
/// 绝不自动回落 DHT/公共会话。
async fn probe_magnet_isolated(
    app: &Arc<App>, settings: &Settings, task: &Arc<TorrentTask>,
    gen: u64, url: &str,
) -> Result<Option<librqbit::ListOnlyResponse>, String> {
    let session = ensure_torrent_session(app, settings, true).await
        .map_err(|e| format!("种子引擎启动失败：{e}"))?;
    let only_files = task.only_files.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let opts = librqbit::AddTorrentOptions {
        list_only: true,
        output_folder: Some(settings.download_dir.clone()),
        only_files: if only_files.is_empty() { None } else { Some(only_files) },
        trackers: None,
        ..Default::default()
    };
    let add = librqbit::AddTorrent::from_url(rewrite_magnet_trackers(url));
    let fut = session.add_torrent(add, Some(opts));
    tokio::pin!(fut);
    let deadline = tokio::time::Instant::now() + MAGNET_PROBE_TIMEOUT;
    loop {
        match tokio::time::timeout(Duration::from_secs(1), &mut fut).await {
            Ok(Ok(librqbit::AddTorrentResponse::ListOnly(resp))) => return Ok(Some(resp)),
            Ok(Ok(_)) => return Err("隔离确认元数据失败：引擎返回了意外结果。没有改走 DHT 或公共 tracker。".into()),
            Ok(Err(e)) => return Err(format!(
                "隔离确认元数据失败：{}。只问了磁力自带的 tracker，没有改走 DHT 或公共 tracker；检查 tracker 是否可用，或换 .torrent 文件添加。",
                redact_sensitive_text(&format!("{e}")))),
            Err(_) => {
                let abandoned = task.generation.load(Ordering::SeqCst) != gen
                    || app.tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().all(|e| e.id != task.id)
                    || matches!(*task.state.lock().unwrap_or_else(|e| e.into_inner()),
                                TaskState::Paused | TaskState::Scheduled);
                if abandoned { return Ok(None); }
                if tokio::time::Instant::now() >= deadline {
                    return Err("隔离确认元数据超时（180 秒）：磁力自带的 tracker 没给出可用 peer。没有改走 DHT 或公共 tracker。点继续可重新隔离确认，或换 .torrent 文件添加。".into());
                }
            }
        }
    }
}
fn torrent_session_for(task: &TorrentTask) -> Option<Arc<librqbit::Session>> {
    let app = app();
    let has_handle = task.handle.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let private = if has_handle {
        task.in_private_session.load(Ordering::SeqCst)
    } else {
        task.is_private.load(Ordering::SeqCst)
    };
    if private {
        // 私有任务绝不回落公共会话：句柄在私有会话里，拿公共会话操作
        // 轻则失败、重则把私有种子带进带 DHT/全局 tracker 的会话
        app.torrent_session_private.lock().unwrap_or_else(|e| e.into_inner()).clone()
    } else {
        app.torrent_session.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}
/// 自家 peer_id 前缀：BEP 20 两字符码 LB（留白 LiuBai；BD 已被野外
/// 未知客户端占用、故不用 BlankDown 首字母），版本四位只报大版本+次版本、
/// 补丁位填 0（0.2.x → -LB0200-），少暴露补丁版。随机尾每次建会话
/// 新生成、不落盘；公开/私有会话各生成一个、天然不同。绝不冒充
/// qBittorrent 等白名单客户端（私有站封号项）。
fn blankdown_peer_id_prefix() -> [u8; 8] {
    let mut parts = env!("CARGO_PKG_VERSION").split('.');
    let major: u8 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let minor: u8 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    // Azureus 式版本位是单字符数字（>9 用字母映射，librqbit 同款表）
    let digit = |d: u8| -> u8 {
        *b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz.-"
            .get(d as usize).unwrap_or(&b'0')
    };
    // 四位版本各占一位：大版本.次版本.0.0（0.2.x → 0200）
    [b'-', b'L', b'B', digit(major), digit(minor), b'0', b'0', b'-']
}
async fn ensure_torrent_session(app: &Arc<App>, settings: &Settings, private: bool)
    -> Result<Arc<librqbit::Session>, String> {
    let slot = if private { &app.torrent_session_private } else { &app.torrent_session };
    if let Some(s) = slot.lock().unwrap_or_else(|e| e.into_inner()).clone() { return Ok(s); }
    let _guard = if private { app.torrent_session_private_init.lock().await }
        else { app.torrent_session_init.lock().await };
    if let Some(s) = slot.lock().unwrap_or_else(|e| e.into_inner()).clone() { return Ok(s); }
    let dir = PathBuf::from(&settings.download_dir);
    let _ = std::fs::create_dir_all(&dir);
    // private 独立会话：关 DHT、空 tracker，只用种子自带 announce（P0-7 闸门）
    let trackers: std::collections::HashSet<url::Url> = if private { Default::default() } else {
        effective_trackers(settings).iter()
            .filter_map(|l| url::Url::parse(&engine_tracker_url(l)).ok()).collect()
    };
    let mut disable_dht = private || !settings.bt_dht;
    if !disable_dht && std::fs::create_dir_all(data_dir()).is_err() { disable_dht = true; }
    let peer_id = librqbit::generate_peer_id(&blankdown_peer_id_prefix());
    let mut last_err = String::new();
    'outer: loop {
        for range in bt_listen_port_ranges() {
            let range = if private { (range.start + 1000)..(range.end + 1000) } else { range };
            let opts = librqbit::SessionOptions {
                disable_dht,
                dht_config: if disable_dht { None } else {
                    Some(librqbit::dht::PersistentDhtConfig {
                        dump_interval: Some(Duration::from_secs(60)),
                        config_filename: Some(data_dir().join("dht.json")),
                    })
                },
                trackers: trackers.clone(),
                listen_port_range: Some(range),
                enable_upnp_port_forwarding: false,
                peer_id: Some(peer_id),
                // 种子校验排队（同时只校验一个）：多路读闪存互抢只剩发热，
                // 先恢复的先可用（libtorrent 同款取舍）
                concurrent_init_limit: Some(1),
                ratelimits: librqbit::limits::LimitsConfig {
                    upload_bps: kbps_to_bps(settings.bt_upload_limit_kbps),
                    download_bps: kbps_to_bps(settings.speed_limit_kbps),
                },
                ..Default::default()
            };
            match librqbit::Session::new_with_opts(dir.clone(), opts).await {
                Ok(s) => {
                    if !private {
                        app.bt_listen_port.store(s.tcp_listen_port().unwrap_or(0) as u64, Ordering::SeqCst);
                    }
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
                    return Ok(s);
                }
                Err(e) => {
                    last_err = format!("{e:#}");
                    if last_err.contains("listening") || last_err.contains("no free TCP") { continue; }
                    if !disable_dht && last_err.to_lowercase().contains("dht") {
                        disable_dht = true;
                        continue 'outer;
                    }
                    break 'outer;
                }
            }
        }
        break;
    }
    Err(last_err)
}
pub fn add_torrent(url: String) -> u64 {
    add_torrent_opts(url, AddOptions::default())
}
pub fn add_torrent_opts(url: String, opts: AddOptions) -> u64 {
    let app = app();
    let id = alloc_task_id();
    let scheduled = opts.is_scheduled();
    let (url, magnet_error) = if url.trim().to_lowercase().starts_with("magnet:") {
        match sanitize_magnet(&url) {
            Ok(clean) => (clean, None),
            Err(e) => (url, Some(e)),
        }
    } else {
        (url, None)
    };
    let (state, error) = if let Some(e) = magnet_error {
        (TaskState::Error, Some(e))
    } else if !current_settings().bt_enabled {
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
        save_dir_pinned: AtomicBool::new(false),
        speed_limit_kbps: AtomicU64::new(clamp_speed_limit_kbps(opts.speed_limit_kbps)),
        scheduled_at: AtomicU64::new(if scheduled { opts.scheduled_at } else { 0 }),
        auto_retry_count: AtomicU32::new(0),
        next_retry_at: AtomicU64::new(0),
        path: Mutex::new(None),
        category: Mutex::new(current_settings().match_category(
            &magnet_name(&url).unwrap_or_default()).name),
        meta: meta_from_opts(&opts),
        generation: AtomicU64::new(0), adding: AtomicBool::new(false),
        is_private: AtomicBool::new(false), in_private_session: AtomicBool::new(false), has_webseeds: AtomicBool::new(false),
        webseeds: Mutex::new(Vec::new()),
        torrent_source: Mutex::new(if opts.torrent_source.is_empty() {
            if url.to_lowercase().starts_with("magnet:") { "magnet".into() } else { "url".into() }
        } else { opts.torrent_source.clone() }),
        torrent_file: Mutex::new(None),
        uploaded_bytes: AtomicU64::new(0),
        seed_intent: Mutex::new(String::new()),
        seed_active_ms: AtomicU64::new(0), seed_idle_ms: AtomicU64::new(0),
        last_upload_snapshot: AtomicU64::new(0), last_seed_tick: Mutex::new(None),
        probe_started_at: AtomicU64::new(now_unix()),
        only_files: Mutex::new(opts.only_files.clone()),
        task_trackers: Mutex::new(opts.task_trackers.clone()),
        task_tracker_tiers: Mutex::new(Vec::new()),
        file_list: Mutex::new(Vec::new()),
        upload_limit_kbps: AtomicU64::new(0),
    });
    if let Some(bytes) = &opts.torrent_bytes {
        // .torrent 原始字节直喂：先存私有副本，重启可恢复（不进日志/备份）
        let dir = data_dir().join("torrents");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("pending-{id}.torrent"));
        if std::fs::write(&file, bytes).is_ok() {
            *task.torrent_file.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(file.to_string_lossy().into_owned());
            *task.torrent_source.lock().unwrap_or_else(|e| e.into_inner()) = "file".into();
        }
    }
    // 磁力 ws=/tr= 提取：webseeds 标注未使用，tr 进单任务层
    if url.to_lowercase().starts_with("magnet:") {
        let mut ws = Vec::new(); let mut trs = Vec::new();
        for part in url.split('&') {
            if let Some(v) = part.strip_prefix("ws=") { ws.push(percent_decode(v)); }
            if let Some(v) = part.strip_prefix("tr=") { trs.push(percent_decode(v)); }
        }
        if !ws.is_empty() {
            task.has_webseeds.store(true, Ordering::SeqCst);
            *task.webseeds.lock().unwrap_or_else(|e| e.into_inner()) = ws;
        }
        if task.task_trackers.lock().unwrap_or_else(|e| e.into_inner()).is_empty() && !trs.is_empty() {
            *task.task_trackers.lock().unwrap_or_else(|e| e.into_inner()) = trs;
        }
        if magnet_looks_private(&url) {
            task.is_private.store(true, Ordering::SeqCst);
        }
    }
    app.tasks.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::new(TaskEntry { id, kind: TaskKind::Torrent(task.clone()) }));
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

/// 种子落盘目录优先级：记录已钉死目录 > 建任务指定 > 跟随上次 >
/// 分类命中（或“其他”设了自定义目录）> 下载目录。改设置只影响新任务，
/// 老任务重启继续去旧目录校验续下，不去新目录重下、旧数据不孤儿。
fn resolve_torrent_output_dir(settings: &Settings, recorded: Option<&str>,
                              explicit: Option<&str>, name: &str) -> String {
    if let Some(d) = recorded.map(|d| d.trim()).filter(|d| !d.is_empty()) {
        return d.to_string();
    }
    if let Some(d) = explicit.map(|d| d.trim()).filter(|d| !d.is_empty()) {
        return d.to_string();
    }
    if settings.follow_last_dir && !settings.last_save_dir.trim().is_empty() {
        return settings.last_save_dir.trim().to_string();
    }
    if settings.classify {
        // 种子没有文件名扩展名可判时不硬塞“其他”子文件夹
        let cat = settings.match_category_opt(name)
            .or_else(|| settings.categories.iter().find(|c| c.name == "其他" && !c.dir.trim().is_empty()).cloned());
        if let Some(cat) = cat {
            return settings.category_dir(&cat).to_string_lossy().into_owned();
        }
    }
    settings.download_dir.clone()
}
fn start_torrent(task: Arc<TorrentTask>) {
    let app = app();
    // 种子吃同时任务数：名额满了排队（已下完重新入引擎做种不占名额）
    let already_done = task.cached_total.load(Ordering::SeqCst) > 0
        && task.cached_downloaded.load(Ordering::SeqCst) >= task.cached_total.load(Ordering::SeqCst);
    if !already_done
        && active_download_count_excluding(task.id) >= current_settings().max_concurrent {
        task.clock.stop();
        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Queued;
        save_tasks();
        return;
    }
    if !current_settings().bt_enabled {
        task.clock.stop();
        *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some("种子/磁力功能已在设置里关闭，去「种子与磁力」打开后再继续。".into());
        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
        save_tasks();
        return;
    }
    // 存量任务防线：旧版本存下的磁力（大写 scheme/带 so=/坏 btmh/纯 v2）
    // 启动时再过一遍拦截规范化，坏的当场报错，绝不原样喂引擎。
    let url = if task.url.trim().to_lowercase().starts_with("magnet:") {
        match sanitize_magnet(&task.url) {
            Ok(clean) => clean,
            Err(e) => {
                task.clock.stop();
                *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
                save_tasks();
                return;
            }
        }
    } else {
        task.url.clone()
    };
    task.seed_stopped.store(false, Ordering::SeqCst);
    task.clock.start();
    *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Probing;
    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    task.probe_started_at.store(now_unix(), Ordering::SeqCst);
    // generation 防孤儿（P0-6）：本次入引擎代次，暂停/删除递增，过期回调丢弃
    let gen = task.generation.fetch_add(1, Ordering::SeqCst) + 1;
    task.adding.store(true, Ordering::SeqCst);
    let settings = app.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let app2 = app.clone();
    app.runtime.spawn(async move {
        let app = app2;
        // 先拿到 .torrent 字节（本地副本/远程拉取）解析 private/webseeds，再选会话
        let mut torrent_bytes: Option<Vec<u8>> = None;
        if !url.starts_with("magnet:") {
            let local = task.torrent_file.lock().unwrap_or_else(|e| e.into_inner()).clone();
            torrent_bytes = local.as_ref().and_then(|f| std::fs::read(f).ok());
            if torrent_bytes.is_none() {
                match fetch_bytes(&url) {
                    Ok(bytes) => torrent_bytes = Some(bytes),
                    Err(e) => {
                        task.adding.store(false, Ordering::SeqCst);
                        task.clock.stop();
                        *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("种子文件下载失败：{e}"));
                        *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
                        save_tasks();
                        return;
                    }
                }
            }
        } else if let Some(f) = task.torrent_file.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            torrent_bytes = std::fs::read(&f).ok();
        }
        let mut probe_seen_peers: Vec<std::net::SocketAddr> = Vec::new();
        let mut probed = false;
        if url.starts_with("magnet:") && torrent_bytes.is_none()
            && !task.is_private.load(Ordering::SeqCst)
            && magnet_route(&url) == MagnetRoute::ProbeIsolated
        {
            match probe_magnet_isolated(&app, &settings, &task, gen, &url).await {
                Ok(Some(resp)) => {
                    probed = true;
                    probe_seen_peers = resp.seen_peers;
                    torrent_bytes = Some(resp.torrent_bytes.to_vec());
                }
                Ok(None) => {
                    task.adding.store(false, Ordering::SeqCst);
                    save_tasks();
                    return;
                }
                Err(e) => {
                    task.adding.store(false, Ordering::SeqCst);
                    task.clock.stop();
                    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
                    save_tasks();
                    return;
                }
            }
        }
        if let Some(bytes) = &torrent_bytes {
            if let Some(meta) = parse_torrent_meta(bytes) {
                if meta.meta_version >= 2 && !meta.has_pieces {
                    task.adding.store(false, Ordering::SeqCst);
                    task.clock.stop();
                    *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                        "这是纯 v2 种子，当前引擎只支持 v1/混合种子，下不了。".into());
                    *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
                    save_tasks();
                    return;
                }
                task.is_private.store(meta.private, Ordering::SeqCst);
                if !meta.webseeds.is_empty() {
                    task.has_webseeds.store(true, Ordering::SeqCst);
                    *task.webseeds.lock().unwrap_or_else(|e| e.into_inner()) = meta.webseeds.clone();
                }
                if !meta.files.is_empty() {
                    *task.file_list.lock().unwrap_or_else(|e| e.into_inner()) = meta.files.clone();
                }
                if meta.total > 0 { task.cached_total.store(meta.total, Ordering::SeqCst); }
                if !meta.name.is_empty() {
                    *task.name.lock().unwrap_or_else(|e| e.into_inner()) = sanitize_filename(&meta.name);
                }
                let announce_is_relay = meta.announce.iter().any(|a|
                    a.contains("/tracker-relay/") || a.starts_with("udp://127.0.0.1"));
                if (meta.private || probed) && !announce_is_relay {
                    // 私有/探针确认副本持久化（passkey 在 announce 里，不进备份/日志）；
                    // relay 地址重启即死，不存，重启重新隔离探针（安全回落）
                    let dir = data_dir().join("torrents");
                    let _ = std::fs::create_dir_all(&dir);
                    let mut h = Sha256::new(); h.update(bytes);
                    let tag: String = h.finalize().iter().take(20).map(|b| format!("{b:02x}")).collect();
                    let file = dir.join(format!("{tag}.torrent"));
                    if std::fs::write(&file, bytes).is_ok() {
                        *task.torrent_file.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(file.to_string_lossy().into_owned());
                    }
                }
                // 自带 tracker + tier 结构存任务（scrape 健康度/详情展示用；
                // 压平喂引擎的仍是 task_trackers，tier 只保留结构）
                if task.task_trackers.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                    && !meta.announce.is_empty() {
                    *task.task_trackers.lock().unwrap_or_else(|e| e.into_inner()) = meta.announce.clone();
                }
                if !meta.announce_tiers.is_empty() {
                    *task.task_tracker_tiers.lock().unwrap_or_else(|e| e.into_inner()) =
                        meta.announce_tiers.clone();
                }
            }
        }
        if url.starts_with("magnet:") && magnet_looks_private(&url) {
            task.is_private.store(true, Ordering::SeqCst);
        }
        let private = task.is_private.load(Ordering::SeqCst);
        let session = match ensure_torrent_session(&app, &settings, private).await {
            Ok(s) => s,
            Err(e) => {
                task.adding.store(false, Ordering::SeqCst);
                task.clock.stop();
                *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("种子引擎启动失败：{e}"));
                *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
                save_tasks();
                return;
            }
        };
        let add = if url.starts_with("magnet:") && torrent_bytes.is_none() {
            librqbit::AddTorrent::from_url(rewrite_magnet_trackers(&url))
        } else {
            // announce 带 passkey 时换 relay 再喂引擎（info 不变，见 rewrite_torrent_announce）
            librqbit::AddTorrent::from_bytes(
                rewrite_torrent_announce(&torrent_bytes.clone().unwrap_or_default()))
        };
        let pinned = task.save_dir_pinned.load(Ordering::SeqCst);
        let saved_dir = task.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (recorded, explicit) = if pinned {
            (saved_dir.as_deref(), None)
        } else {
            (None, saved_dir.as_deref())
        };
        let output_base = resolve_torrent_output_dir(
            &settings, recorded, explicit, &task.name.lock().unwrap_or_else(|e| e.into_inner()).clone());
        if let Err(e) = std::fs::create_dir_all(&output_base) {
            task.adding.store(false, Ordering::SeqCst);
            task.clock.stop();
            *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                "种子保存目录建不了（{output_base}）：{}。没有改去别的目录重下，检查目录权限或存储空间后再继续。", errno_message(&e)));
            *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
            save_tasks();
            return;
        }
        if !pinned {
            if let Some(d) = explicit.map(|d| d.trim()).filter(|d| !d.is_empty()) {
                remember_last_save_dir(Path::new(d));
            }
            *task.save_dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(output_base.clone());
            task.save_dir_pinned.store(true, Ordering::SeqCst);
            save_tasks();
        }
        let output_folder = Some(output_base.clone());
        let only_files = task.only_files.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let task_trackers = task.task_trackers.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let opts = librqbit::AddTorrentOptions {
            overwrite: true,
            output_folder,
            only_files: if only_files.is_empty() { None } else { Some(only_files) },
            trackers: if task_trackers.is_empty() { None }
                else { Some(engine_trackers(&task_trackers)) },
            initial_peers: if probe_seen_peers.is_empty() { None }
                else { Some(probe_seen_peers.into_iter().take(64).collect()) },
            ratelimits: librqbit::limits::LimitsConfig {
                upload_bps: kbps_to_bps(task.upload_limit_kbps.load(Ordering::SeqCst)),
                download_bps: kbps_to_bps(task.speed_limit_kbps.load(Ordering::SeqCst)),
            },
            ..Default::default()
        };
        match session.add_torrent(add, Some(opts)).await {
            Ok(resp) => {
                task.adding.store(false, Ordering::SeqCst);
                if let Some(handle) = resp.into_handle() {
                    // 过期代次/任务已删：移出引擎不留孤儿（P0-6）
                    let still_exists = app.tasks.lock().unwrap_or_else(|e| e.into_inner())
                        .iter().any(|e| e.id == task.id);
                    if task.generation.load(Ordering::SeqCst) != gen || !still_exists {
                        let tid = handle.id();
                        let _ = session.delete(tid.into(), false).await;
                        return;
                    }
                    if *task.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Paused {
                        // 探测期被暂停：保持暂停，不偷偷开下
                        task.in_private_session.store(private, Ordering::SeqCst);
                        *task.handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.clone());
                        let _ = session.pause(&handle).await;
                        save_tasks();
                        return;
                    }
                    if let Some(n) = handle.name() {
                        *task.name.lock().unwrap_or_else(|e| e.into_inner()) = n.clone();
                        *task.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                            Path::new(&output_base).join(sanitize_filename(&n)).to_string_lossy().into_owned());
                        *task.category.lock().unwrap_or_else(|e| e.into_inner()) = current_settings().match_category(&n).name;
                    }
                    task.in_private_session.store(private, Ordering::SeqCst);
                    *task.handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                    *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Downloading;
                }
            }
            Err(e) => {
                task.adding.store(false, Ordering::SeqCst);
                if task.generation.load(Ordering::SeqCst) != gen {
                    return; // 过期错误丢弃
                }
                task.clock.stop();
                *task.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("添加种子失败：{}。磁力链接可能没人做种，元数据拿不到。", redact_sensitive_text(&format!("{e}"))));
                *task.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Error;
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
    global_conn_budget().set_limit(cs.global_conn_limit);
    for session in [app().torrent_session.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                    app().torrent_session_private.lock().unwrap_or_else(|e| e.into_inner()).clone()]
        .into_iter().flatten() {
        session.ratelimits.set_upload_bps(kbps_to_bps(cs.bt_upload_limit_kbps));
        session.ratelimits.set_download_bps(kbps_to_bps(cs.speed_limit_kbps));
    }
}

/// 做种策略监控：下完后按设置决定继续做种还是停。
/// 分享率 = 已上传/总大小；做种时长从完成时刻算。任一达到上限就停做种（任务记录保留）。
fn seed_policy_tick() {
    let settings = current_settings();
    let app = app();
    let torrents: Vec<Arc<TorrentTask>> = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| match &e.kind {
        TaskKind::Torrent(t) => Some(t.clone()),
        _ => None,
    }).collect();
    let mut seeding_active = 0usize;
    for t in &torrents {
        let handle = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(h) = handle else { continue };
        let stats = h.stats();
        // 累计上传持久化（P1-25）：会话内增量累加，重启不清零
        let snap = t.last_upload_snapshot.load(Ordering::SeqCst);
        let delta = if stats.uploaded_bytes >= snap { stats.uploaded_bytes - snap } else { stats.uploaded_bytes };
        if delta > 0 {
            t.uploaded_bytes.fetch_add(delta, Ordering::SeqCst);
        }
        t.last_upload_snapshot.store(stats.uploaded_bytes, Ordering::SeqCst);
        // 校验中不判完成/不做种策略（progress_bytes 是已校验量）
        if matches!(stats.state, librqbit::TorrentStatsState::Initializing) || !stats.finished {
            continue;
        }
        if *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Downloading {
            if t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                *t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()) = "seeding".into();
            }
            mark_done_torrent(t);
            // 自动解压（种子单文件压缩包）
            if t.meta.auto_unzip || settings.auto_unzip_default {
                if let Some(path) = t.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    let p = PathBuf::from(path);
                    if p.is_file() {
                        let t2 = t.clone();
                        std::thread::spawn(move || {
                            match auto_unzip_file(&p) {
                                Ok(n) => *t2.meta.unzip_state.lock().unwrap_or_else(|e| e.into_inner()) = format!("done:{n}"),
                                Err(e) => *t2.meta.unzip_state.lock().unwrap_or_else(|e| e.into_inner()) = format!("error:{e}"),
                            }
                            save_tasks();
                        });
                    }
                }
            }
        }
        // 活跃/无活跃时长累计（tick 间隔实测）
        {
            let now = Instant::now();
            let mut last = t.last_seed_tick.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = *last {
                let ms = now.saturating_duration_since(prev).as_millis() as u64;
                if !t.seed_stopped.load(Ordering::SeqCst) {
                    if delta > 0 {
                        t.seed_active_ms.fetch_add(ms, Ordering::SeqCst);
                        t.seed_idle_ms.store(0, Ordering::SeqCst);
                    } else {
                        t.seed_idle_ms.fetch_add(ms, Ordering::SeqCst);
                    }
                }
            }
            *last = Some(now);
        }
        let intent = t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if intent == "stopped_manual" {
            if !t.seed_stopped.load(Ordering::SeqCst) {
                t.seed_stopped.store(true, Ordering::SeqCst);
                pause_torrent_handle(t, &h);
            }
            continue;
        }
        if t.seed_stopped.load(Ordering::SeqCst) && intent != "queued" {
            continue;
        }
        let uploaded = t.uploaded_bytes.load(Ordering::SeqCst);
        let ratio_hit = settings.bt_seed_ratio_x100 > 0 && stats.total_bytes > 0
            && uploaded.saturating_mul(100) >= stats.total_bytes.saturating_mul(settings.bt_seed_ratio_x100);
        let time_hit = settings.bt_seed_time_mins > 0
            && t.seed_active_ms.load(Ordering::SeqCst) >= settings.bt_seed_time_mins * 60 * 1000;
        let idle_hit = settings.bt_seed_idle_mins > 0
            && t.seed_idle_ms.load(Ordering::SeqCst) >= settings.bt_seed_idle_mins * 60 * 1000;
        // 关 bt_enabled 总开关真停已跑种子；关做种/到限停种（P1-25）
        if !settings.bt_enabled || !settings.bt_seed_enabled || ratio_hit || time_hit || idle_hit {
            t.seed_stopped.store(true, Ordering::SeqCst);
            *t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()) = "stopped_policy".into();
            pause_torrent_handle(t, &h);
            save_tasks();
            continue;
        }
        // 做种排队（P2-12）：同时做种上限，超出排队；有名额时恢复
        seeding_active += 1;
        if seeding_active > settings.max_seeding_tasks {
            *t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()) = "queued".into();
            t.seed_stopped.store(true, Ordering::SeqCst);
            pause_torrent_handle(t, &h);
        } else if intent == "queued" {
            *t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()) = "seeding".into();
            t.seed_stopped.store(false, Ordering::SeqCst);
            if let Some(session) = torrent_session_for(t) {
                let h2 = h.clone();
                app.runtime.spawn(async move { let _ = session.unpause(&h2).await; });
            }
        }
    }
}
fn pause_torrent_handle(t: &Arc<TorrentTask>, h: &Arc<librqbit::ManagedTorrent>) {
    // pause 失败下轮 tick 重试（seed_stopped 已置但 intent 驱动重试见 tick 入口）
    if let Some(session) = torrent_session_for(t) {
        let h2 = h.clone();
        app().runtime.spawn(async move {
            for _ in 0..3 {
                if session.pause(&h2).await.is_ok() { break; }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }
}

/// 全局限速直链+种子合计：直链走全局限速器，种子会话限速 = 全局 - 直链当前速度
/// （最低 16KiB/s，低于单块请求令牌桶会拒请求断连接，宁可合计略超也不断种子）。
fn global_limit_tick() {
    let settings = current_settings();
    let sessions: Vec<_> = [app().torrent_session.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        app().torrent_session_private.lock().unwrap_or_else(|e| e.into_inner()).clone()]
        .into_iter().flatten().collect();
    if sessions.is_empty() { return; }
    if settings.speed_limit_kbps == 0 {
        for session in &sessions { session.ratelimits.set_download_bps(None); }
        return;
    }
    static SAMPLE: OnceLock<Mutex<(Instant, u64)>> = OnceLock::new();
    let sample = SAMPLE.get_or_init(|| Mutex::new((Instant::now(), 0)));
    let http_downloaded: u64 = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|e| match &e.kind {
        TaskKind::Http(t) => t.downloaded.load(Ordering::SeqCst),
        _ => 0,
    }).sum();
    let http_bps = {
        let mut g = sample.lock().unwrap_or_else(|e| e.into_inner());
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
    for session in &sessions { session.ratelimits.set_download_bps(std::num::NonZeroU32::new(torrent_bps.min(u32::MAX as u64) as u32)); }
}

/// 停掉种子引擎里的任务（清理已完成/自动清理时用，文件保留）。
fn stop_torrent_engine(t: &TorrentTask) {
    let app = app();
    let session_opt = torrent_session_for(t);
                        let handle_opt = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
        let tid = handle.id();
        app.runtime.spawn(async move {
            let _ = session.delete(tid.into(), false).await;
        });
    }
    *t.handle.lock().unwrap_or_else(|e| e.into_inner()) = None;
    t.seed_stopped.store(true, Ordering::SeqCst);
}

/// 已完成记录自动清理：超过保留天数的 done 记录删掉（文件保留）。
fn auto_clean_done() {
    let days = current_settings().auto_clean_done_days;
    if days == 0 {
        return;
    }
    let cutoff = now_unix().saturating_sub(days.saturating_mul(86400));
    // 做种中的 Done 豁免自动清（P1-21）
    let app = app();
    let expired: Vec<Arc<TorrentTask>> = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| match &e.kind {
        TaskKind::Torrent(t) if *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Done
            && t.finished_at.load(Ordering::SeqCst) > 0
            && t.finished_at.load(Ordering::SeqCst) < cutoff => Some(t.clone()),
        _ => None,
    }).collect();
    for t in &expired {
        stop_torrent_engine(t); // 清理记录前先停做种
    }
    let before = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).len();
    app.tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|e| {
        let (state, finished_at) = match &e.kind {
            TaskKind::Http(t) => (*t.state.lock().unwrap_or_else(|e| e.into_inner()), t.finished_at.load(Ordering::SeqCst)),
            TaskKind::Torrent(t) => (*t.state.lock().unwrap_or_else(|e| e.into_inner()), t.finished_at.load(Ordering::SeqCst)),
        };
        let seeding = match &e.kind {
            TaskKind::Torrent(t) => !t.seed_stopped.load(Ordering::SeqCst)
                && t.handle.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
            _ => false,
        };
        !(state == TaskState::Done && finished_at > 0 && finished_at < cutoff && !seeding)
    });
    // 条数上限默认 1000：超出的最旧 Done 先清（做种豁免）
    {
        let mut tasks = app.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if tasks.len() > 1000 {
            let mut done_idx: Vec<(u64, usize)> = tasks.iter().enumerate().filter_map(|(i, e)| {
                let (state, finished_at, seeding) = match &e.kind {
                    TaskKind::Http(t) => (*t.state.lock().unwrap_or_else(|e| e.into_inner()), t.finished_at.load(Ordering::SeqCst), false),
                    TaskKind::Torrent(t) => (*t.state.lock().unwrap_or_else(|e| e.into_inner()), t.finished_at.load(Ordering::SeqCst),
                        !t.seed_stopped.load(Ordering::SeqCst) && t.handle.lock().unwrap_or_else(|e| e.into_inner()).is_some()),
                };
                (state == TaskState::Done && !seeding).then_some((finished_at, i))
            }).collect();
            done_idx.sort();
            let excess = tasks.len() - 1000;
            let remove: std::collections::HashSet<usize> =
                done_idx.into_iter().take(excess).map(|(_, i)| i).collect();
            let mut i = 0usize;
            tasks.retain(|_| { let keep = !remove.contains(&i); i += 1; keep });
        }
    }
    if app.tasks.lock().unwrap_or_else(|e| e.into_inner()).len() != before {
        save_tasks();
    }
}

/// 定时下载到点启动（后台 tick 每几秒查一次，持久化在任务记录里，重启不丢）。
fn scheduled_tick() {
    let now = now_unix();
    let due: Vec<u64> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| {
        let (state, at) = match &e.kind {
            TaskKind::Http(t) => (*t.state.lock().unwrap_or_else(|e| e.into_inner()), t.scheduled_at.load(Ordering::SeqCst)),
            TaskKind::Torrent(t) => (*t.state.lock().unwrap_or_else(|e| e.into_inner()), t.scheduled_at.load(Ordering::SeqCst)),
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
                    *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Paused;
                }
                TaskKind::Torrent(t) => {
                    t.scheduled_at.store(0, Ordering::SeqCst);
                    *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Paused;
                }
            }
        }
        resume_task_inner(id, false);
    }
    if had_due {
        save_tasks();
    }
    // Retry-After 挂起到期自动继续（手动暂停不被拉起：paused_by 必须是 retry_after）
    let retry_due: Vec<u64> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| {
        if let TaskKind::Http(t) = &e.kind {
            let until = t.retry_after_until.load(Ordering::SeqCst);
            if until > 0 && until <= now && !t.retry_after_manual.load(Ordering::SeqCst)
                && t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()).as_str() == "retry_after"
                && *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Paused {
                return Some(e.id);
            }
        }
        None
    }).collect();
    for id in retry_due {
        if let Some(entry) = find_task(id) {
            if let TaskKind::Http(t) = &entry.kind {
                t.retry_after_until.store(0, Ordering::SeqCst);
                *t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
            }
        }
        resume_task_inner(id, false);
    }
    update_speed_samples();
}

const MAX_AUTO_RETRY: u32 = 12;
/// 断网自动重试退避：第 n 次等 base×2^n 秒（base 至少 15 秒），封顶 15 分钟。
fn auto_retry_delay_secs(count: u32, retry_interval_secs: u64) -> u64 {
    let base = retry_interval_secs.max(15);
    base.saturating_mul(1u64 << count.min(6)).min(900)
}
/// 永久性失败（重试也没用）不自动重试：403/404、功能关闭、格式不对、磁盘问题等。
/// 429（限流）算临时问题，可以重试。
/// 按 error_code 判永久错误（文案会改、code 不会）：盘满/写坏/编码不支持
/// 等自动重试只会反复撞墙，必须等用户处置。
fn is_permanent_error_code(code: &str) -> bool {
    matches!(code, "enospc" | "write_error" | "content_encoding_unsupported"
        | "multipart_byteranges" | "login_page" | "part_missing" | "hash_mismatch"
        | "http_407" | "http_451") // 代理认证/法律阻断自动重试只会反复撞墙
}
fn is_permanent_error(msg: &str) -> bool {
    if msg.contains("429") || msg.contains("408") || msg.contains("425")
        || msg.contains("421") {
        return false; // 时机问题可重试，别被「服务器返回 4」误判永久
    }
    if msg.contains("451") || msg.contains("407") {
        return true;
    }
    // ENOSPC 文案对齐：errno_message 实际写「磁盘空间不够了（ENOSPC）」，
    // 旧关键词「磁盘可能满」永远对不上，盘满任务会被自动重试反复拉起撞墙
    ["403", "404", "文件不存在", "文件不在了", "已在设置里关闭", "格式不对",
     "建不了下载文件夹", "磁盘可能满", "磁盘空间不够", "空间不够", "ENOSPC",
     "No space left", "没权限写", "只读的（EROFS）", "文件名太长",
     "改名失败", "打不开临时文件", "服务器返回 4",
     "压缩传输", "multipart", "登录网页"]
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
    let entries: Vec<Arc<TaskEntry>> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for entry in entries {
        let (state, error, count, next, error_code) = match &entry.kind {
            TaskKind::Http(t) => (*t.state.lock().unwrap_or_else(|e| e.into_inner()), t.error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                t.auto_retry_count.load(Ordering::SeqCst), t.next_retry_at.load(Ordering::SeqCst),
                t.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            TaskKind::Torrent(t) => (*t.state.lock().unwrap_or_else(|e| e.into_inner()), t.error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                t.auto_retry_count.load(Ordering::SeqCst), t.next_retry_at.load(Ordering::SeqCst),
                t.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()).clone()),
        };
        if state != TaskState::Error || count >= MAX_AUTO_RETRY {
            continue;
        }
        if is_permanent_error_code(&error_code)
            || error.as_deref().map(is_permanent_error).unwrap_or(false) {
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
    let url = &normalize_http_url(url);
    let settings = current_settings();
    let candidates = settings.ua_candidates(host_of(url).as_deref());
    let mut last_err = String::new();
    for (key, ua) in &candidates {
        match fetch_bytes_once(url, ua) {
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
fn fetch_bytes_once(url: &str, ua: &str) -> Result<Vec<u8>, String> {
    let resp = call_with_family_fallback(url, |ag| ag.get(url).header("User-Agent", ua)
        .header("Accept-Encoding", ACCEPT_ENCODING_IDENTITY).call())
        .map_err(|e| friendly_http_error(&e))?;
    if resp.status().as_u16() >= 400 {
        return Err(format!("服务器返回 {}，种子文件下载失败。", resp.status().as_u16()));
    }
    let encodings = content_encodings(resp.headers());
    if encodings.is_empty() {
        if let Some(cl) = resp.headers().get("content-length")
            .and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()) {
            if cl > MAX_TORRENT_BYTES {
                return Err(format!("种子文件太大（{}MB），超过 16MB 上限，不像正常 .torrent。", cl / 1024 / 1024));
            }
        }
    }
    // 压缩响应不许把压缩字节当 bencode：gzip/deflate/br 解压，zstd 明确报错
    let raw = resp.into_body().into_reader();
    let mut reader: Box<dyn Read + Send> = match decodable_encoding(&encodings) {
        Some(enc) => decode_reader(Some(enc), raw),
        None if encodings.is_empty() => decode_reader(None, raw),
        None => return Err(format!(
            "服务器把种子文件用 {} 压缩传输了，当前解不了这个编码，已拒绝把压缩数据当种子文件。", encodings.join(","))),
    };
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
    let mut found = None;
    for part in url.split(['?', '&']) {
        if part.len() > 3 && part[..3].eq_ignore_ascii_case("dn=") {
            let v = percent_decode(&part[3..].replace('+', " "));
            if !v.trim().is_empty() { found = Some(v); } // dn 最后非空（P1-22）
        }
    }
    found.map(|n| sanitize_filename(&n.chars().take(200).collect::<String>()))
}
fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32; let mut nbits = 0u32; let mut out = Vec::new();
    for c in s.to_uppercase().chars() {
        let v = match c { 'A'..='Z' => c as u32 - 'A' as u32, '2'..='7' => c as u32 - '2' as u32 + 26, _ => return None };
        bits = (bits << 5) | v; nbits += 5;
        if nbits >= 8 { nbits -= 8; out.push((bits >> nbits) as u8); }
    }
    Some(out)
}
/// 百分号编码规范化（去重键专用，不用于请求 URL）：%XX 十六进制统一大写；
/// decode_unreserved 时把未保留字符（A-Za-z0-9-._~）的编码解回原字符。
fn normalize_percent(s: &str, decode_unreserved: bool) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len()
            && (b[i + 1] as char).is_ascii_hexdigit() && (b[i + 2] as char).is_ascii_hexdigit() {
            let hex = &s[i + 1..i + 3];
            let byte = u8::from_str_radix(hex, 16).unwrap_or(0);
            if decode_unreserved && (byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~')) {
                out.push(byte as char);
            } else {
                out.push('%');
                out.push_str(&hex.to_ascii_uppercase());
            }
            i += 3;
        } else {
            // 按 char 推进，避免切碎多字节
            let ch_len = s[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            out.push_str(&s[i..i + ch_len]);
            i += ch_len;
        }
    }
    out
}
/// 去重键（P1-22）：磁力按 infohash 规范形（hex/base32 同一），直链规范化 host/端口/片段。
fn link_dedup_key(url: &str) -> String {
    let t = url.trim();
    if t.to_lowercase().starts_with("magnet:") {
        if let Ok(clean) = sanitize_magnet(t) {
            for part in clean.split('&') {
                let part = part.strip_prefix("magnet:?").unwrap_or(part);
                if let Some(h) = part.strip_prefix("xt=urn:btih:") {
                    if h.len() == 32 {
                        if let Some(bytes) = base32_decode(h) {
                            return format!("magnet:{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>());
                        }
                    }
                    return format!("magnet:{}", h.to_lowercase());
                }
            }
        }
        return format!("magnet:{}", t.to_lowercase());
    }
    match url::Url::parse(&normalize_http_url(t)) {
        Ok(mut u) => {
            u.set_fragment(None);
            let host = u.host_str().unwrap_or("").to_lowercase()
                .trim_end_matches('.').to_string();
            if !host.contains(':') {
                let _ = u.set_host(Some(&host));
            }
            if (u.scheme() == "http" && u.port() == Some(80)) || (u.scheme() == "https" && u.port() == Some(443)) {
                let _ = u.set_port(None);
            }
            // 百分号编码统一：十六进制大写；路径里未保留字符编码解回原字
            // （%7E 与 ~ 同一文件），保留字符编码（%2F）绝不解开；
            // query 只统一大小写，不解码不排序（签名链接参数顺序可能参与签名）
            let path = normalize_percent(u.path(), true);
            let _ = u.set_path(&path);
            if let Some(q) = u.query().map(|q| normalize_percent(q, false)) {
                u.set_query(Some(&q));
            }
            u.to_string()
        }
        Err(_) => t.to_string(),
    }
}

pub fn is_torrent_link(url: &str) -> bool {
    let lower = url.to_lowercase();
    lower.starts_with("magnet:")
        || lower.split(['?', '#']).next().map(|p| p.ends_with(".torrent")).unwrap_or(false)
}
/// btih 精确校验：40 位 hex 或 32 位 base32（A-Z2-7），全零拒。
/// 旧版只查 >=32 位字母数字，截断 hash 也放行建任务、永远拿不到元数据。
fn valid_btih_hash(h: &str) -> bool {
    let h = h.to_lowercase();
    if h.len() == 40 {
        h.chars().all(|c| c.is_ascii_hexdigit()) && h.chars().any(|c| c != '0')
    } else if h.len() == 32 {
        h.chars().all(|c| ('a'..='z').contains(&c) || ('2'..='7').contains(&c))
            && h.chars().any(|c| c != 'a')
    } else {
        false
    }
}
/// btmh 精确校验：1220 前缀（SHA-256 multihash）+ 64 位 hex。
/// 1220+56 位 base32 形态会让 librqbit-core 解码 panic，必须在入口拦下。
fn valid_btmh_hash(h: &str) -> bool {
    let h = h.to_lowercase();
    h.len() == 68 && h.starts_with("1220")
        && h[4..].chars().all(|c| c.is_ascii_hexdigit())
        && h[4..].chars().any(|c| c != '0')
}
/// 参数段反复百分号解码（最多 3 轮）供分类：防 so%3D、%73o=、
/// xt=urn%3Abtmh%3A… 这类编码绕过（引擎 query_pairs 会解码后执行）。
fn decode_param_repeated(seg: &str) -> String {
    let mut cur = seg.to_string();
    for _ in 0..3 {
        let next = percent_decode(&cur);
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}
/// 磁力拦截规范化：喂引擎的串只喂这里的输出，不喂用户原文。
/// - 剥全部 so=（含编码绕过）：librqbit 无上限展开文件下标会爆内存，
///   且分享链接不该替用户选文件；
/// - 坏 btmh/坏 btih/未知 xt 剥掉（引擎对未知 xt 整条拒、坏 btmh 会 panic），
///   混合链接保留有效 v1 照常下；
/// - 纯 v2（只有有效 btmh）当场中文拒：引擎只支持 v1，假支持只会误导；
/// - btih 精确 40hex/32base32（base32 转大写，引擎只认大写），
///   截断/损坏 hash 建任务前拒并说人话；
/// - scheme/参数名/URN 大小写规范化，其余参数（dn/tr 等）原样保留编码。
fn sanitize_magnet(text: &str) -> Result<String, String> {
    let owned;
    let mut t = text.trim();
    // 整条编码 / &amp; / 中文标点去尾（P1-22）
    if t.to_lowercase().starts_with("magnet%3a") {
        owned = percent_decode(t);
        t = &owned;
    }
    let owned2;
    if t.contains("&amp;") {
        owned2 = t.replace("&amp;", "&");
        t = &owned2;
    }
    let t = t.trim_end_matches(['。', '，', '；', '）', '】', '」', '、', ' ']);
    if t.len() > 64 * 1024 {
        return Err("磁力链接太长（超过 64KB），不像正常链接，没有创建任务。".into());
    }
    if t.len() < 8 || !t[..8].eq_ignore_ascii_case("magnet:?") {
        return Err("这不是有效的磁力链接（要 magnet:?xt=urn:btih:… 开头），没有创建任务。".into());
    }
    let mut kept: Vec<String> = Vec::new();
    let (mut valid_btih, mut valid_btmh, mut bad_btih, mut bad_btmh) = (false, false, false, false);
    let mut btih_seen: Option<String> = None;
    let mut dn_last: Option<String> = None;
    let mut tr_count = 0usize;
    for seg in t[8..].split('&') {
        if seg.is_empty() {
            continue;
        }
        let decoded = decode_param_repeated(seg);
        let dl = decoded.to_lowercase();
        let key = dl.split('=').next().unwrap_or("");
        if key == "so" || dl.contains(";so=") || dl.contains("&so=") {
            continue; // so= 一律剥掉，不执行
        }
        if key == "xt" {
            let value = decoded.split_once('=').map(|(_, v)| v.trim()).unwrap_or("");
            let vl = value.to_lowercase();
            if let Some(h) = vl.strip_prefix("urn:btih:") {
                if valid_btih_hash(h) {
                    let key_norm = if h.len() == 32 {
                        base32_decode(h).map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<String>())
                            .unwrap_or_else(|| h.to_string())
                    } else { h.to_string() };
                    if let Some(prev) = &btih_seen {
                        if *prev != key_norm {
                            return Err("磁力链接里有两个不同的 info-hash，无法确定下哪个，没有创建任务。".into());
                        }
                    } else {
                        btih_seen = Some(key_norm);
                    }
                    valid_btih = true;
                    let norm = if h.len() == 32 { h.to_uppercase() } else { h.to_string() };
                    let seg_norm = format!("xt=urn:btih:{norm}");
                    if !kept.contains(&seg_norm) {
                        kept.push(seg_norm);
                    }
                } else {
                    bad_btih = true;
                }
            } else if let Some(h) = vl.strip_prefix("urn:btmh:") {
                if valid_btmh_hash(h) {
                    valid_btmh = true;
                    let seg_norm = format!("xt=urn:btmh:{h}");
                    if !kept.contains(&seg_norm) {
                        kept.push(seg_norm);
                    }
                } else {
                    bad_btmh = true;
                }
            }
            // 未知 xt 剥掉，不连坐整条链接
            continue;
        }
        // 已知参数名规范化小写（DN=/TR= 引擎不认），值保留原始编码
        let key_norm = if key.starts_with("tr.") { "tr" } else { key };
        if key_norm == "dn" {
            if let Some((_, v)) = seg.split_once('=') {
                if !percent_decode(v).trim().is_empty() {
                    dn_last = Some(format!("dn={}", v.chars().take(600).collect::<String>()));
                }
                continue;
            }
        }
        if key_norm == "tr" {
            tr_count += 1;
            if tr_count > 200 { continue; } // tr 上限 200
            if let Some((_, v)) = seg.split_once('=') {
                kept.push(format!("tr={v}"));
                continue;
            }
        }
        if matches!(key_norm, "x.pe" | "ws" | "xs" | "as" | "xl" | "kt") {
            if let Some((_, v)) = seg.split_once('=') {
                kept.push(format!("{key_norm}={v}"));
                continue;
            }
        }
        kept.push(seg.to_string());
    }
    if valid_btih {
        if let Some(dn) = dn_last { kept.push(dn); }
        Ok(format!("magnet:?{}", kept.join("&")))
    } else if valid_btmh {
        Err("这是纯 v2 磁力链接（只有 btmh），当前引擎只支持 v1/混合链接，下不了。请换带 btih 的磁力链接或 .torrent 文件。".into())
    } else if bad_btih {
        Err("磁力链接不完整或已损坏：info-hash 长度/字符不对（要 40 位十六进制或 32 位 base32），多半是复制时少了一截。复制完整链接再试，没有创建任务。".into())
    } else if bad_btmh {
        Err("磁力链接里的 v2 hash（btmh）不完整或已损坏，且没有可用的 v1 hash，下不了。复制完整链接再试，没有创建任务。".into())
    } else {
        Err("磁力链接缺少有效的 info-hash（xt=urn:btih:…），下不了。复制完整的磁力链接再试，没有创建任务。".into())
    }
}
/// 严格校验下载链接：协议大小写不敏感；磁力须有精确有效的 v1 btih
/// （纯 v2/截断 hash 一律无效，理由见 sanitize_magnet）。
pub fn valid_download_link(text: &str) -> bool {
    let raw = text.trim();
    if raw.len() < 10 || raw.len() > 64 * 1024 || raw.eq_ignore_ascii_case("null") {
        return false;
    }
    // 中文域名/未编码中文路径先规范化再判（空格路径编码后合法）；
    // 磁力含空格仍非法（参数会被截断）
    if raw.to_lowercase().starts_with("magnet:") && raw.contains(char::is_whitespace) {
        return false;
    }
    let normalized = normalize_http_url(raw);
    let t = normalized.as_str();
    let lower = t.to_lowercase();
    if lower.starts_with("magnet:") {
        return sanitize_magnet(t).is_ok();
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
    host.rsplit('.').next().map(|tld| tld.len() >= 2
        && (tld.chars().all(|c| c.is_ascii_alphabetic()) || tld.starts_with("xn--"))).unwrap_or(false)
}
pub fn looks_like_download_link(text: &str) -> bool {
    valid_download_link(text)
}

// ---------- 剪贴板识别（借鉴 IDM/Motrix，只认链接样子，隐私优先） ----------
/// 免打扰剪贴板：直接建任务并记住这条链接，剪贴板里还是它时不再重复建。
/// 种子功能关闭时不偷偷建失败任务，只给一条原因提示。
fn silent_add_clipboard(link: &str) {
    let app = app();
    if is_torrent_link(link) && !current_settings().bt_enabled {
        *app.clipboard_notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            "剪贴板里是种子/磁力链接，但种子功能已在设置里关闭，没有自动添加。".into(),
        );
        remember_dismissed(link);
        return;
    }
    let _ = add_link(link, Vec::new(), AddOptions::default());
    remember_dismissed(link);
    *app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn report_clipboard(text: &str) {
    let app = app();
    if !app.settings.lock().unwrap_or_else(|e| e.into_inner()).clipboard_watch {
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
    *app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *app.clipboard_notice.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if app.clipboard_dismissed.lock().unwrap_or_else(|e| e.into_inner()).contains(&t) {
        *app.clipboard_seen.lock().unwrap_or_else(|e| e.into_inner()) = t;
        return;
    }
    // 复制自己任务的链接不反弹提示
    let own = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|e| match &e.kind {
        TaskKind::Http(x) => x.url == t,
        TaskKind::Torrent(x) => x.url == t,
    });
    if own {
        *app.clipboard_seen.lock().unwrap_or_else(|e| e.into_inner()) = t;
        return;
    }
    {
        let mut seen = app.clipboard_seen.lock().unwrap_or_else(|e| e.into_inner());
        if *seen == t {
            return;
        }
        *seen = t.clone();
    }
    if !valid_download_link(&t) {
        let reason = if lower.starts_with("magnet:") {
            sanitize_magnet(&t).err()
                .unwrap_or_else(|| "剪贴板里的磁力链接格式不对，下不了。复制完整的磁力链接再试。".into())
        } else if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            "剪贴板里的链接协议不支持：只支持 http/https 直链和磁力链接。".to_string()
        } else {
            "剪贴板里的链接格式不对：主机名不像有效域名/IP，可能复制时少了一截。下不了，重新复制完整链接再试。".to_string()
        };
        *app.clipboard_notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason.to_string());
        return;
    }
    if !current_settings().clipboard_link_allowed(&t) {
        return;
    }
    if lower.starts_with("magnet:?") {
        if current_settings().silent_download {
            silent_add_clipboard(&t);
        } else {
            *app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
        }
        return;
    }
    // v0.2.9 先提示后探测：复制完立刻弹，HEAD 探测后台跑，
    // 探出是网页/下不了再撤下提示并说明原因，不让用户干等网络。
    if !current_settings().silent_download {
        *app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(t.clone());
    }
    std::thread::spawn(move || {
        let result = probe_head_only(&t, &[]);
        let app = crate::app();
        if app.clipboard_gen.load(Ordering::SeqCst) != gen {
            return;
        }
        match result {
            Ok(p) if p.content_type.contains("text/html") => {
                *app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
                *app.clipboard_notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                    "剪贴板里的链接打开是网页、不是文件，下不了。需要文件直链，或在浏览器里找到真正的下载链接再复制。".into(),
                );
            }
            Ok(_) => {
                if current_settings().silent_download {
                    silent_add_clipboard(&t);
                } else {
                    *app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
                }
            }
            Err(e) if e.contains("405") || e.contains("501") => {
                // 服务器不支持 HEAD 探测，不消耗链接直接提示用户决定
                if current_settings().silent_download {
                    silent_add_clipboard(&t);
                } else {
                    *app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
                }
            }
            Err(e) => {
                *app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
                *app.clipboard_notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("剪贴板里的链接下不了：{e}"));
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

/// 备份 canonical 格式 v2（P1-15/P0-26）：剥代理密码/签名参数/passkey/设备本地字段。
fn make_backup(settings: &Settings, tasks: &[SavedTask]) -> serde_json::Value {
    make_backup_report(settings, tasks).0
}
fn make_backup_report(settings: &Settings, tasks: &[SavedTask]) -> (serde_json::Value, usize) {
    let mut stripped = 0usize;
    let mut settings = settings.clone();
    let (proxy, n) = strip_url_secrets(&settings.proxy_url);
    settings.proxy_url = proxy; stripped += n;
    for field in [&mut settings.bt_trackers, &mut settings.bt_subscription_trackers,
                  &mut settings.bt_user_trackers] {
        let lines: Vec<String> = field.lines().map(|l| {
            let (clean, n) = strip_url_secrets(l.trim());
            stripped += n;
            clean
        }).collect();
        *field = lines.join("\n");
    }
    // 设备本地字段不进备份
    settings.ua_host_memory.clear();
    settings.ua_host_memory_at.clear();
    settings.host_conn_caps.clear();
    settings.last_save_dir = String::new();
    let tasks: Vec<SavedTask> = tasks.iter().filter(|t| !t.incognito).map(|t| {
        let mut t = t.clone();
        stripped += t.headers.len();
        t.headers = Vec::new();
        let (url, n) = strip_url_secrets(&t.url);
        t.url = url; stripped += n;
        t.backup_urls = t.backup_urls.iter().map(|u| {
            let (clean, n) = strip_url_secrets(u); stripped += n; clean
        }).collect();
        t.task_trackers = t.task_trackers.iter().map(|u| {
            let (clean, n) = strip_url_secrets(u); stripped += n; clean
        }).collect();
        t.webseeds = t.webseeds.iter().map(|u| {
            let (clean, n) = strip_url_secrets(u); stripped += n; clean
        }).collect();
        t.torrent_file = None; // 私有种子副本/passkey 不进备份
        t
    }).collect();
    let stats = load_stats();
    let stats_clean = serde_json::json!({
        "total_downloaded": stats["total_downloaded"], "total_uploaded": stats["total_uploaded"],
        "days": stats["days"]}); // 域名账本不进备份
    (serde_json::json!({
        "app": "BlankDown",
        "version": BACKUP_SCHEMA_VERSION,
        "schema_version": BACKUP_SCHEMA_VERSION,
        "app_version": env!("CARGO_PKG_VERSION"),
        "exported_at": now_unix(),
        "stripped_secrets": stripped,
        "settings": serde_json::to_value(&settings).unwrap_or(serde_json::json!({})),
        "tasks": serde_json::to_value(&tasks).unwrap_or(serde_json::json!([])),
        "stats": stats_clean,
    }), stripped)
}
struct BackupParsed {
    settings: Option<Settings>,
    settings_raw: Option<serde_json::Value>,
    tasks: Vec<SavedTask>,
    bad_tasks: usize,
    unknown_fields: usize,
    version: u64,
    stats: Option<serde_json::Value>,
}
fn parse_backup_full(v: &serde_json::Value) -> Result<BackupParsed, String> {
    let root = if v.get("backup").is_some() { &v["backup"] } else { v };
    // legacy 界面套：backup_version 字段
    let version = root.get("schema_version").and_then(|x| x.as_u64())
        .or_else(|| root.get("version").and_then(|x| x.as_u64()))
        .or_else(|| root.get("backup_version").and_then(|x| x.as_u64()))
        .unwrap_or(1);
    if version > BACKUP_SCHEMA_VERSION {
        return Err(format!("备份是更新版本（v{version}）导出的，当前应用只认到 v{BACKUP_SCHEMA_VERSION}，请先升级应用再导入。"));
    }
    if let Some(app_name) = root.get("app").and_then(|x| x.as_str()) {
        if app_name != "BlankDown" && app_name != "liubai-downloader" {
            return Err("这不像 BlankDown 的备份文件。".into());
        }
    }
    let (settings, settings_raw) = match root.get("settings") {
        Some(sv) if !sv.is_null() => {
            let mut parsed = settings_from_value(sv);
            parsed.normalize();
            (Some(parsed), Some(sv.clone()))
        }
        _ => (None, None),
    };
    let mut tasks = Vec::new();
    let mut bad_tasks = 0usize;
    let mut unknown_fields = 0usize;
    if let Some(arr) = root.get("tasks").and_then(|t| t.as_array()) {
        for rec in arr {
            match serde_json::from_value::<SavedTask>(rec.clone()) {
                Ok(mut st) => {
                    unknown_fields += st.extra.len();
                    if st.state == TaskState::Unknown { st.state = TaskState::Paused; }
                    tasks.push(st);
                }
                Err(_) => bad_tasks += 1,
            }
        }
    }
    if settings.is_none() && tasks.is_empty() && bad_tasks == 0 {
        return Err("这不像 BlankDown 的备份文件（没有 settings 也没有 tasks）。".into());
    }
    Ok(BackupParsed { settings, settings_raw, tasks, bad_tasks, unknown_fields,
        version, stats: root.get("stats").cloned() })
}
fn parse_backup(v: &serde_json::Value) -> Result<(Option<Settings>, Vec<SavedTask>), String> {
    let p = parse_backup_full(v)?;
    Ok((p.settings, p.tasks))
}
fn backup_preview(v: &serde_json::Value) -> Result<serde_json::Value, String> {
    let p = parse_backup_full(v)?;
    let existing_uuids: std::collections::HashSet<String> = snapshot_saved_tasks()
        .iter().map(|t| t.uuid.clone()).filter(|u| !u.is_empty()).collect();
    let dup = p.tasks.iter().filter(|t| !t.uuid.is_empty() && existing_uuids.contains(&t.uuid)).count();
    Ok(serde_json::json!({
        "ok": true, "version": p.version, "tasks": p.tasks.len(),
        "bad_tasks": p.bad_tasks, "unknown_fields": p.unknown_fields,
        "duplicates": dup, "has_settings": p.settings.is_some(),
        "states": {
            "done": p.tasks.iter().filter(|t| t.state == TaskState::Done).count(),
            "paused": p.tasks.iter().filter(|t| t.state == TaskState::Paused).count(),
            "error": p.tasks.iter().filter(|t| t.state == TaskState::Error).count(),
            "scheduled": p.tasks.iter().filter(|t| t.state == TaskState::Scheduled).count(),
        }}))
}
fn import_snapshot_path() -> PathBuf { data_dir().join("liubai-import-snapshot.json") }
fn import_backup(v: &serde_json::Value, replace: bool) -> Result<(usize, usize), String> {
    import_backup_mode(v, if replace { "replace" } else { "merge" })
        .map(|r| (r["imported"].as_u64().unwrap_or(0) as usize,
                  r["skipped"].as_u64().unwrap_or(0) as usize))
}
/// 三档策略（P1-15）：all 全部用备份 / tasks_only 只导任务 / smart 智能合并保留本机目录代理。
fn import_backup_mode(v: &serde_json::Value, mode: &str) -> Result<serde_json::Value, String> {
    let parsed = parse_backup_full(v)?;
    let app = app();
    // 导入前快照（可撤销，P0-30）
    let snapshot = make_backup(&current_settings(), &snapshot_saved_tasks());
    let _ = atomic_write(&import_snapshot_path(), &snapshot.to_string());
    journal_append("backup_import_start", 0, mode);
    let mut settings_applied = false;
    if mode != "tasks_only" {
        if let Some(mut s) = parsed.settings.clone() {
            let current = current_settings();
            // 缺字段保留现值：备份里没写的关键字段不冲掉本机
            if let Some(raw) = &parsed.settings_raw {
                if raw.get("bt_trackers").is_none() && raw.get("bt_user_trackers").is_none() {
                    s.bt_user_trackers = current.bt_user_trackers.clone();
                    s.bt_subscription_trackers = current.bt_subscription_trackers.clone();
                }
                if raw.get("clipboard_extensions").is_none() {
                    s.clipboard_extensions = current.clipboard_extensions.clone();
                    s.clipboard_extensions_set = current.clipboard_extensions_set;
                }
                if raw.get("categories").is_none() {
                    s.categories = current.categories.clone();
                }
            }
            if mode == "smart" {
                s.download_dir = current.download_dir.clone();
                s.proxy_url = current.proxy_url.clone();
                s.last_save_dir = current.last_save_dir.clone();
            } else {
                if s.download_dir.trim().is_empty() || std::fs::create_dir_all(s.download_dir.trim()).is_err() {
                    s.download_dir = current.download_dir.clone();
                }
                if s.proxy_url.is_empty() || s.proxy_url.contains("***") {
                    // 脱敏/缺失代理：保留本机（新主机端口在 smart 档说明，all 档同样不静默丢）
                    if !current.proxy_url.is_empty() { s.proxy_url = current.proxy_url.clone(); }
                }
            }
            s.normalize();
            // 失败刹车：落盘失败不替换内存设置
            save_settings_result(&s)?;
            *app.settings.lock().unwrap_or_else(|e| e.into_inner()) = s;
            settings_applied = true;
        }
    }
    if mode == "replace" {
        let old: Vec<Arc<TaskEntry>> = std::mem::take(&mut *app.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        for e in old {
            match &e.kind {
                TaskKind::Http(t) => {
                    t.clock.stop();
                    t.cancelled.store(true, Ordering::SeqCst);
                    t.paused.store(true, Ordering::SeqCst);
                }
                TaskKind::Torrent(t) => {
                    t.clock.stop();
                    t.generation.fetch_add(1, Ordering::SeqCst);
                    stop_torrent_engine(t);
                }
            }
        }
    }
    let existing_uuids: std::collections::HashSet<String> = snapshot_saved_tasks()
        .iter().map(|t| t.uuid.clone()).filter(|u| !u.is_empty()).collect();
    let (mut imported, mut skipped) = (0usize, parsed.bad_tasks);
    for st in parsed.tasks {
        // UUID 幂等：同 uuid 已存在跳过（同链接多任务靠 uuid 区分，不再按 URL 吃掉）
        if !st.uuid.is_empty() && existing_uuids.contains(&st.uuid) {
            skipped += 1;
            continue;
        }
        if st.kind == "http" && !valid_download_link(&st.url) && !st.url.starts_with("ftp") {
            skipped += 1;
            continue;
        }
        let id = alloc_task_id();
        app.tasks.lock().unwrap_or_else(|e| e.into_inner()).push(entry_from_saved(st, Some(id)));
        imported += 1;
    }
    if let Some(stats) = &parsed.stats {
        let merged = merge_stats_max(&load_stats(), stats);
        let _ = atomic_write(&stats_path(), &merged.to_string());
    }
    save_tasks_result()?;
    journal_append("backup_import_done", 0, &format!("imported={imported} skipped={skipped}"));
    Ok(serde_json::json!({"ok": true, "imported": imported, "skipped": skipped,
        "bad_tasks": parsed.bad_tasks, "unknown_fields": parsed.unknown_fields,
        "settings_applied": settings_applied, "snapshot": true}))
}
fn undo_import() -> Result<serde_json::Value, String> {
    let text = std::fs::read_to_string(import_snapshot_path())
        .map_err(|_| "没有可撤销的导入快照。".to_string())?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    // 撤销=用快照 replace 恢复（不再生成新快照覆盖）
    let parsed = parse_backup_full(&v)?;
    let app = app();
    if let Some(s) = parsed.settings {
        save_settings_result(&s)?;
        *app.settings.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }
    let old: Vec<Arc<TaskEntry>> = std::mem::take(&mut *app.tasks.lock().unwrap_or_else(|e| e.into_inner()));
    for e in old {
        match &e.kind {
            TaskKind::Http(t) => { t.cancelled.store(true, Ordering::SeqCst); t.paused.store(true, Ordering::SeqCst); }
            TaskKind::Torrent(t) => { t.generation.fetch_add(1, Ordering::SeqCst); stop_torrent_engine(t); }
        }
    }
    let mut n = 0usize;
    for st in parsed.tasks {
        let id = alloc_task_id();
        app.tasks.lock().unwrap_or_else(|e| e.into_inner()).push(entry_from_saved(st, Some(id)));
        n += 1;
    }
    save_tasks_result()?;
    Ok(serde_json::json!({"ok": true, "restored": n}))
}

// ---------- 任务操作 ----------
fn find_task(id: u64) -> Option<Arc<TaskEntry>> {
    app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|t| t.id == id).cloned()
}

fn pause_task(id: u64) { pause_task_source(id, "manual"); }
fn pause_task_source(id: u64, source: &str) {
    if let Some(entry) = find_task(id) {
        match &entry.kind {
            TaskKind::Http(t) => *t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = source.into(),
            TaskKind::Torrent(t) => {
                *t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = source.into();
                // 只有手动暂停才记 stopped_manual；守护暂停保留 seeding 意图，
                // 回到不计费网络时 apply_guard 能自动恢复做种
                if source == "manual"
                    && *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Done {
                    *t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()) = "stopped_manual".into();
                }
                if t.adding.load(Ordering::SeqCst) {
                    // 探测期暂停：状态先 Paused，回调认代次/状态保持暂停
                }
            }
        }
    }
    pause_task_inner(id);
    save_tasks();
    promote_queued();
}
fn pause_task_inner(id: u64) {
    if let Some(entry) = find_task(id) {
        match &entry.kind {
            TaskKind::Http(t) => {
                if *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Done {
                    return;
                }
                t.clock.stop();
                t.resume_pending.store(false, Ordering::SeqCst);
                t.paused.store(true, Ordering::SeqCst);
                *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Paused;
            }
            TaskKind::Torrent(t) => {
                let state = *t.state.lock().unwrap_or_else(|e| e.into_inner());
                if state == TaskState::Done {
                    // 已完成但在做种：暂停=停做种，状态保持已完成
                    if !t.seed_stopped.load(Ordering::SeqCst) {
                        t.seed_stopped.store(true, Ordering::SeqCst);
                        let app = app();
                        let session_opt = torrent_session_for(t);
                        let handle_opt = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
                let session_opt = torrent_session_for(t);
                        let handle_opt = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
                    app.runtime.spawn(async move {
                        let _ = session.pause(&handle).await;
                    });
                }
                *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Paused;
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
                let state = *t.state.lock().unwrap_or_else(|e| e.into_inner());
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
                    *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Downloading;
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
                    t.retry_after_until.store(0, Ordering::SeqCst);
                    t.retry_after_manual.store(false, Ordering::SeqCst);
                    *t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
                    if state == TaskState::Error {
                        t.validator_restarts.store(0, Ordering::SeqCst);
                    }
                }
                spawn_http(t.clone());
            }
            TaskKind::Torrent(t) => {
                let state = *t.state.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(state, TaskState::Downloading | TaskState::Probing) {
                    return;
                }
                if state == TaskState::Done {
                    *t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()) = "seeding".into();
                    // 恢复做种：有 handle 直接 unpause；重启后没 handle 重新入引擎校验后做种
                    if t.handle.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
                        t.seed_stopped.store(false, Ordering::SeqCst);
                        start_torrent(t.clone());
                    } else if t.seed_stopped.load(Ordering::SeqCst) {
                        t.seed_stopped.store(false, Ordering::SeqCst);
                        let app = app();
                        let session_opt = torrent_session_for(t);
                        let handle_opt = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
                if t.handle.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
                    start_torrent(t.clone()); // 重启恢复的种子重新入引擎
                } else if active_download_count_excluding(t.id) >= current_settings().max_concurrent {
                    // 准入总闸（P1-49）：unpause 不绕名额
                    *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Queued;
                    save_tasks();
                } else {
                    let app = app();
                    let session_opt = torrent_session_for(t);
                        let handle_opt = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let (Some(session), Some(handle)) = (session_opt, handle_opt) {
                        app.runtime.spawn(async move {
                            let _ = session.unpause(&handle).await;
                        });
                    }
                    t.seed_stopped.store(false, Ordering::SeqCst);
                    t.clock.start();
                    *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Downloading;
                }
            }
        }
    }
}
/// 全部暂停：下载中/探测中/排队/定时的都停（定时任务暂停后不再自动开始，手动继续才下）。
fn pause_all_tasks() -> usize {
    let ids: Vec<u64> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| {
        let active = match &e.kind {
            TaskKind::Http(t) => matches!(*t.state.lock().unwrap_or_else(|e| e.into_inner()),
                TaskState::Downloading | TaskState::Probing | TaskState::Queued | TaskState::Scheduled),
            TaskKind::Torrent(t) => matches!(*t.state.lock().unwrap_or_else(|e| e.into_inner()),
                TaskState::Downloading | TaskState::Probing | TaskState::Queued | TaskState::Scheduled)
                || (*t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Done && !t.seed_stopped.load(Ordering::SeqCst)
                    && t.handle.lock().unwrap_or_else(|e| e.into_inner()).is_some()),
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
    let ids: Vec<u64> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| {
        let state = match &e.kind {
            TaskKind::Http(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()),
            TaskKind::Torrent(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()),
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
        TaskKind::Http(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()),
        TaskKind::Torrent(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()),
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
            *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Scheduled;
        }
        TaskKind::Torrent(t) => {
            // 先把定时写好落盘，再停引擎；停失败任务也还是定时状态，不会丢
            t.scheduled_at.store(at, Ordering::SeqCst);
            t.clock.stop();
            *t.state.lock().unwrap_or_else(|e| e.into_inner()) = TaskState::Scheduled;
            save_tasks();
            let app = app();
            let session_opt = torrent_session_for(t);
                        let handle_opt = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
                let state = *t.state.lock().unwrap_or_else(|e| e.into_inner());
                let was_active = matches!(state, TaskState::Downloading | TaskState::Probing)
                    || (state == TaskState::Done && !t.seed_stopped.load(Ordering::SeqCst));
                let handle = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let session = torrent_session_for(t);
                if let (Some(handle), Some(session)) = (handle, session) {
                    let stats = handle.stats();
                    t.cached_downloaded.store(torrent_progress_display(
                        matches!(stats.state, librqbit::TorrentStatsState::Initializing),
                        stats.progress_bytes,
                        t.cached_downloaded.load(Ordering::SeqCst)).0, Ordering::SeqCst);
                    t.cached_total.store(stats.total_bytes, Ordering::SeqCst);
                    let task = t.clone();
                    app().runtime.spawn(async move {
                        let tid = handle.id();
                        let _ = session.delete(tid.into(), false).await;
                        *task.handle.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        // 移出引擎期间用户暂停/删除了任务，就不要擅自恢复
                        let state_now = *task.state.lock().unwrap_or_else(|e| e.into_inner());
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
    if name.is_empty() { return false; }
    let Some(entry) = find_task(id) else { return false };
    match &entry.kind {
        TaskKind::Http(t) => {
            let state = *t.state.lock().unwrap_or_else(|e| e.into_inner());
            if state == TaskState::Done {
                let mut path = t.path.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(old) = path.clone() {
                    if old.exists() {
                        let target = old.with_file_name(&name);
                        if target != old {
                            if target.exists() || target_reserved_by_other(id, &target) { return false; }
                            if std::fs::rename(&old, &target).is_err() { return false; }
                            *path = Some(target);
                        }
                    }
                }
                *t.name.lock().unwrap_or_else(|e| e.into_inner()) = name;
            } else {
                // 下载中改名：desired_name 完成时生效（P1-20）
                *t.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.clone());
                *t.name.lock().unwrap_or_else(|e| e.into_inner()) = name;
            }
        }
        TaskKind::Torrent(t) => {
            *t.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.clone());
            *t.name.lock().unwrap_or_else(|e| e.into_inner()) = name;
        }
    }
    save_tasks();
    true
}
/// 手动算完成哈希（直链已完成任务）：后台算，算完详情下发 hash_sha256。
fn compute_task_hash(id: u64) -> bool {
    let Some(entry) = find_task(id) else { return false };
    match &entry.kind {
        TaskKind::Http(t) => {
            if *t.state.lock().unwrap_or_else(|e| e.into_inner()) != TaskState::Done {
                return false;
            }
            match t.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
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
fn delete_task(id: u64) { let _ = delete_task_opts(id, false); }
fn path_referenced_by_other(id: u64, path: &Path) -> bool {
    app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|e| {
        if e.id == id { return false; }
        match &e.kind {
            TaskKind::Http(t) => t.path.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(path),
            TaskKind::Torrent(t) => t.path.lock().unwrap_or_else(|e| e.into_inner()).as_deref()
                .map(|p| Path::new(p) == path).unwrap_or(false),
        }
    })
}
fn safe_delete_path(path: &Path) -> bool {
    // 路径安全：不删根/家目录本身、不删太浅的路径
    let s = path.to_string_lossy();
    path.components().count() >= 3 && s.len() > 3
}
/// 删除真语义（P0-24）：返回结果，残留清理，共享路径引用检查，无 handle 种子也删文件。
fn delete_task_opts(id: u64, delete_file: bool) -> Result<serde_json::Value, String> {
    let app = app();
    let entry = find_task(id).ok_or("任务不存在。")?;
    let mut deleted_files = 0usize;
    let mut kept_shared = false;
    match &entry.kind {
        TaskKind::Http(t) => {
            t.clock.stop();
            t.cancelled.store(true, Ordering::SeqCst);
            t.paused.store(true, Ordering::SeqCst);
            release_target(id);
            if let Some(path) = t.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                let done = *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Done;
                // 残留一律清：part/sidecar/bak/tmp
                for f in [t.part_file(&path), t.sidecar_file(&path),
                          part_path(&path), sidecar_path(&path)] {
                    if std::fs::remove_file(&f).is_ok() { deleted_files += 1; }
                    let mut bak = f.as_os_str().to_owned(); bak.push(".bak");
                    let _ = std::fs::remove_file(PathBuf::from(bak));
                }
                if done && delete_file {
                    if path_referenced_by_other(id, &path) {
                        kept_shared = true;
                    } else if safe_delete_path(&path) && std::fs::remove_file(&path).is_ok() {
                        deleted_files += 1;
                    }
                }
            }
        }
        TaskKind::Torrent(t) => {
            t.clock.stop();
            t.generation.fetch_add(1, Ordering::SeqCst);
            let handle_opt = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let (Some(session), Some(handle)) = (torrent_session_for(t), handle_opt) {
                let tid = handle.id();
                app.runtime.spawn(async move {
                    let _ = session.delete(tid.into(), delete_file).await;
                });
                if delete_file { deleted_files += 1; }
            } else if delete_file {
                // 无 handle（重启未入引擎）：按记录路径删，不假成功
                if let Some(path_str) = t.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    let path = PathBuf::from(&path_str);
                    if path_referenced_by_other(id, &path) {
                        kept_shared = true;
                    } else if safe_delete_path(&path) {
                        let ok = if path.is_dir() {
                            std::fs::remove_dir_all(&path).is_ok()
                        } else {
                            std::fs::remove_file(&path).is_ok()
                        };
                        if ok { deleted_files += 1; }
                    }
                }
            }
            if let Some(f) = t.torrent_file.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                let _ = std::fs::remove_file(f);
            }
        }
    }
    app.tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|t| t.id != id);
    save_tasks();
    promote_queued();
    journal_append("delete_task", id, &format!("files={deleted_files} shared_kept={kept_shared}"));
    Ok(serde_json::json!({"ok": true, "deleted_files": deleted_files, "kept_shared": kept_shared}))
}
/// 克隆任务（P0-20）：复制上下文新建，种子明确拒绝。
fn clone_task(id: u64) -> Result<u64, String> {
    let entry = find_task(id).ok_or("任务不存在。")?;
    match &entry.kind {
        TaskKind::Torrent(_) => Err("种子任务不能克隆，请重新添加磁力/种子。".into()),
        TaskKind::Http(t) => {
            let mut opts = AddOptions {
                save_dir: t.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                speed_limit_kbps: t.speed_limit_kbps.load(Ordering::SeqCst),
                expected_sha256: t.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                allow_duplicate: true,
                note: t.meta.note.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                tags: t.meta.tags.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                backup_urls: t.backup_urls.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                ..Default::default()
            };
            opts.desired_name = t.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()).clone();
            Ok(add_http_opts(t.url.clone(), t.headers.clone(), opts))
        }
    }
}
/// 定位临时文件认领（P0-22）：校验大小/账本后接上续传。
fn locate_part(id: u64, part: &str) -> Result<serde_json::Value, String> {
    let entry = find_task(id).ok_or("任务不存在。")?;
    let TaskKind::Http(t) = &entry.kind else { return Err("只有直链任务能定位临时文件。".into()) };
    let p = PathBuf::from(part.trim());
    let meta = std::fs::metadata(&p).map_err(|_| "这个文件不存在。".to_string())?;
    let total = t.total.load(Ordering::SeqCst);
    if total > 0 && meta.len() > total {
        return Err(format!("文件比任务总大小还大（{} > {}），不像这个任务的临时文件。", meta.len(), total));
    }
    *t.part_override.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    *t.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
    *t.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    save_tasks();
    Ok(serde_json::json!({"ok": true}))
}
/// 已完成定位（P1-51）：文件被移动后重新指向，验大小/哈希基准。
fn locate_done(id: u64, file: &str) -> Result<serde_json::Value, String> {
    let entry = find_task(id).ok_or("任务不存在。")?;
    let p = PathBuf::from(file.trim());
    if !p.exists() { return Err("这个文件不存在。".into()); }
    match &entry.kind {
        TaskKind::Http(t) => {
            let total = t.total.load(Ordering::SeqCst);
            let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            if total > 0 && len != total {
                return Err(format!("文件大小对不上（{len} ≠ {total}），不像这个任务下完的文件。"));
            }
            *t.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.clone());
            *t.integrity_status.lock().unwrap_or_else(|e| e.into_inner()) = "unverified".into();
            if *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Error {
                mark_done_http(t);
            }
        }
        TaskKind::Torrent(t) => {
            *t.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.to_string_lossy().into_owned());
            if let Some(parent) = p.parent() {
                *t.save_dir.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(parent.to_string_lossy().into_owned());
                t.save_dir_pinned.store(true, Ordering::SeqCst);
            }
        }
    }
    save_tasks();
    Ok(serde_json::json!({"ok": true}))
}
/// 换链接续下（P1-50）：核总长/校验器一致才换。
fn replace_url(id: u64, new_url: &str) -> Result<serde_json::Value, String> {
    let entry = find_task(id).ok_or("任务不存在。")?;
    let TaskKind::Http(t) = &entry.kind else { return Err("只有直链任务能换链接。".into()) };
    if !valid_download_link(new_url) { return Err("新链接格式不对。".into()); }
    let p = probe(new_url, &t.headers)?;
    let total = t.total.load(Ordering::SeqCst);
    if total > 0 {
        match p.total {
            Some(nt) if nt != total => return Err(format!(
                "新链接文件大小对不上（{nt} ≠ {total}），换了会拼坏，没换。")),
            None => return Err("新链接探不到文件大小，无法确认是同一个文件，没换。".into()),
            _ => {}
        }
    }
    if let (Some(saved), Some(observed)) = (
        t.validator.lock().unwrap_or_else(|e| e.into_inner()).clone(), p.validator.clone()) {
        if saved.value != observed.value {
            return Err("新链接文件校验器对不上（可能是另一版），没换。".into());
        }
    }
    // url 是不可变字段：克隆任务上下文到新链接并删旧记录（账本靠 sidecar 续）
    let old_path = t.path.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let opts = AddOptions {
        save_dir: t.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        speed_limit_kbps: t.speed_limit_kbps.load(Ordering::SeqCst),
        expected_sha256: t.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        allow_duplicate: true,
        ..Default::default()
    };
    let new_id = add_http_opts(new_url.to_string(), t.headers.clone(), opts);
    if let (Some(new_entry), Some(path)) = (find_task(new_id), old_path) {
        if let TaskKind::Http(nt) = &new_entry.kind {
            *nt.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.clone());
            *nt.part_override.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(t.part_file(&path));
            *nt.sidecar_override.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(t.sidecar_file(&path));
            nt.total.store(total, Ordering::SeqCst);
            let segs: Vec<Arc<Segment>> = t.segments.lock().unwrap_or_else(|e| e.into_inner()).iter()
                .map(|x| Arc::new(Segment::new(x.start, x.end.load(Ordering::SeqCst), x.done.load(Ordering::SeqCst))))
                .collect();
            nt.downloaded.store(t.downloaded.load(Ordering::SeqCst), Ordering::SeqCst);
            *nt.segments.lock().unwrap_or_else(|e| e.into_inner()) = segs;
            nt.range_mode.store(t.range_mode.load(Ordering::SeqCst), Ordering::SeqCst);
        }
    }
    // 只移除旧记录，不删 part/sidecar（新任务接着用）
    if let Some(old) = find_task(id) {
        if let TaskKind::Http(ot) = &old.kind {
            ot.cancelled.store(true, Ordering::SeqCst);
            ot.paused.store(true, Ordering::SeqCst);
        }
    }
    app().tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|e| e.id != id);
    save_tasks();
    Ok(serde_json::json!({"ok": true, "id": new_id}))
}
/// 任务动作名规范化（A5 路由契约）：安卓 CoreApi 发的是
/// POST /api/task/{id}/note，核心原先只认 note-tags，备注保存必失败。
/// 两条都认、统一到 note-tags；其余动作名原样。改任一端路径前先看
/// 契约测试 note_route_contract。
fn canonical_task_action(action: &str) -> &str {
    match action {
        "note" => "note-tags",
        other => other,
    }
}
fn set_note_tags(id: u64, note: &str, tags: &[String]) -> Result<serde_json::Value, String> {
    if note.chars().count() > 500 { return Err("备注最多 500 字。".into()); }
    let tags = normalize_tags(tags)?;
    let entry = find_task(id).ok_or("任务不存在。")?;
    match &entry.kind {
        TaskKind::Http(t) => {
            *t.meta.note.lock().unwrap_or_else(|e| e.into_inner()) = note.to_string();
            *t.meta.tags.lock().unwrap_or_else(|e| e.into_inner()) = tags;
        }
        TaskKind::Torrent(t) => {
            *t.meta.note.lock().unwrap_or_else(|e| e.into_inner()) = note.to_string();
            *t.meta.tags.lock().unwrap_or_else(|e| e.into_inner()) = tags;
        }
    }
    save_tasks();
    Ok(serde_json::json!({"ok": true}))
}
fn boost_task(id: u64, mins: u64) -> Result<serde_json::Value, String> {
    let entry = find_task(id).ok_or("任务不存在。")?;
    let until = now_unix() + mins.clamp(1, 240) * 60;
    match &entry.kind {
        TaskKind::Http(t) => t.meta.boost_until.store(until, Ordering::SeqCst),
        TaskKind::Torrent(_) => return Err("种子任务不支持加速（做种不暂停、不抢带宽）。".into()),
    }
    BOOST_ACTIVE_UNTIL.store(until, Ordering::SeqCst);
    Ok(serde_json::json!({"ok": true, "boost_until": until, "exempt_bytes": 32 * 1024 * 1024}))
}
fn reorder_tasks(ids: &[u64]) -> serde_json::Value {
    let app = app();
    let mut tasks = app.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let pos: std::collections::HashMap<u64, usize> =
        ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    tasks.sort_by_key(|e| pos.get(&e.id).copied().unwrap_or(usize::MAX));
    drop(tasks);
    save_tasks();
    serde_json::json!({"ok": true})
}

#[cfg(test)]
fn task_json(entry: &TaskEntry) -> serde_json::Value {
    task_json_with(entry, &current_settings())
}
/// settings 由调用方整表克隆一次传入：界面 350ms 轮询整表时，
/// 旧版每个任务克隆 2–3 份完整 Settings（分类表/站点记忆全套）。
fn seg_aggregate(t: &HttpTask) -> Vec<serde_json::Value> {
    // 聚合格 ≤48（P1-3）：段很多时按比例聚合进度
    let segs = t.segments.lock().unwrap_or_else(|e| e.into_inner());
    if segs.is_empty() { return Vec::new(); }
    let total = t.total.load(Ordering::SeqCst);
    if total == 0 || segs.len() <= 48 {
        return segs.iter().map(|sg| serde_json::json!({
            "start": sg.start, "end": sg.end.load(Ordering::SeqCst),
            "done": sg.done.load(Ordering::SeqCst), "active": sg.active.load(Ordering::SeqCst)})).collect();
    }
    let bucket = total.div_ceil(48);
    (0..48).map(|i| {
        let (a, b) = (i * bucket, ((i + 1) * bucket).min(total));
        let done: u64 = segs.iter().map(|sg| {
            let s0 = sg.start; let e0 = sg.end.load(Ordering::SeqCst);
            let d0 = s0 + sg.done.load(Ordering::SeqCst);
            d0.min(b).saturating_sub(s0.max(a)).min(e0.saturating_sub(s0.max(a)))
        }).sum();
        serde_json::json!({"start": a, "end": b, "done": done, "active": false})
    }).collect()
}
fn integrity_status_http(t: &HttpTask) -> String {
    let state = *t.state.lock().unwrap_or_else(|e| e.into_inner());
    if state != TaskState::Done {
        return t.integrity_status.lock().unwrap_or_else(|e| e.into_inner()).clone();
    }
    let path = t.path.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match path {
        None => "missing".into(),
        Some(p) if !p.exists() => "missing".into(),
        Some(p) => {
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let fp = t.fingerprint_size.load(Ordering::SeqCst);
            if fp > 0 && size != fp { return "changed".into(); }
            let cur = t.integrity_status.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if cur.is_empty() { "unverified".into() } else { cur }
        }
    }
}
fn task_json_with(entry: &TaskEntry, settings: &Settings) -> serde_json::Value {
    match &entry.kind {
        TaskKind::Http(t) => {
            let downloaded = t.downloaded.load(Ordering::SeqCst);
            let total = t.total.load(Ordering::SeqCst);
            let state = *t.state.lock().unwrap_or_else(|e| e.into_inner());
            // 下载中且最近 3 秒有数据进来：重试红字是过期的，不下发给界面
            let recent_progress = t.last_progress.lock().unwrap_or_else(|e| e.into_inner()).elapsed() < Duration::from_secs(3);
            let shown_error = {
                if state == TaskState::Done {
                    None // 已完成绝不显示红字（兜底层）
                } else {
                    let err = t.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    match err {
                        Some(_e) if state == TaskState::Downloading && recent_progress => None,
                        other => other,
                    }
                }
            };
            let (active_segments, total_segments) = {
                let segs = t.segments.lock().unwrap_or_else(|e| e.into_inner());
                (segs.iter().filter(|sg| sg.active.load(Ordering::SeqCst) && sg.remaining() > 0).count(),
                 segs.len())
            };
            let expected_sha256 = t.expected_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let hash_sha256 = t.hash_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let hash_ok: serde_json::Value = match (&expected_sha256, &hash_sha256) {
                (Some(exp), Some(actual)) => serde_json::json!(exp == actual),
                _ => serde_json::Value::Null,
            };
            let stored_category = t.category.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let speed = if state == TaskState::Downloading {
                t.speed_ema.lock().unwrap_or_else(|e| e.into_inner()).2
            } else { 0.0 };
            // 同 snapshot：锁先克隆再组装，避免同一表达式重复锁同一把锁自死锁
            let name = t.name.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let path = t.path.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.to_string_lossy().into_owned());
            let notice = t.notice.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let save_dir = t.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let seg_detail: Vec<_> = t.segments.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|sg| serde_json::json!({
                "start": sg.start,
                "end": sg.end.load(Ordering::SeqCst),
                "done": sg.done.load(Ordering::SeqCst),
                "active": sg.active.load(Ordering::SeqCst),
            })).collect();
            let category = if stored_category.is_empty() {
                settings.match_category(&name).name
            } else { stored_category };
            let segment_mode = if matches!(state, TaskState::Downloading | TaskState::Probing) {
                t.segment_mode.lock().unwrap_or_else(|e| e.into_inner()).clone()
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
                "seg_detail": seg_detail,
                "seg_aggregate": seg_aggregate(t),
                "uuid": t.meta.uuid, "created_at": t.meta.created_at,
                "terminal_at": t.meta.terminal_at.load(Ordering::SeqCst),
                "note": t.meta.note.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "tags": t.meta.tags.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "desired_name": t.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "desired_dir": t.meta.desired_dir.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "paused_by": t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "error_code": t.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "has_headers": !t.headers.is_empty(),
                "is_private": false,
                "sensitive_link": url_has_secrets(&t.url) || !t.headers.is_empty(),
                "link_expires_at": t.link_expires_at.load(Ordering::SeqCst),
                "retry_after_until": t.retry_after_until.load(Ordering::SeqCst),
                "integrity_status": integrity_status_http(t),
                "hash_source": t.hash_source.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "hash_progress": t.hash_progress.load(Ordering::SeqCst),
                "mirror_used": t.mirror_used.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "global_conn_active": global_conn_budget().active(),
                "global_conn_limit": settings.global_conn_limit,
                "force_new_copy": t.force_new_copy,
                "incognito": t.meta.incognito,
                "auto_unzip": t.meta.auto_unzip,
                "unzip_state": t.meta.unzip_state.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "rev": t.meta.rev.load(Ordering::SeqCst),
                "boost_until": t.meta.boost_until.load(Ordering::SeqCst),
                "actual_disk_bytes": path.as_ref().map(|p| actual_disk_bytes(Path::new(p))).unwrap_or(0),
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
                // 日志判读字段：段数只活 2 时能分清镜像真限还是我们误记
                "allowed": t.allowed_workers.load(Ordering::SeqCst),
                "allowed_workers": t.allowed_workers.load(Ordering::SeqCst),
                "conn_cap": t.conn_cap.load(Ordering::SeqCst),
                "cap_source": t.cap_source.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "http_403": t.http_403_count.load(Ordering::SeqCst),
                "http_429": t.http_429_count.load(Ordering::SeqCst),
                "http_503": t.http_503_count.load(Ordering::SeqCst),
            })
        }
        TaskKind::Torrent(t) => {
            let handle = t.handle.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let (mut downloaded, mut total, mut speed, mut up_speed, mut uploaded, mut finished) =
                (t.cached_downloaded.load(Ordering::SeqCst), t.cached_total.load(Ordering::SeqCst), 0f64, 0f64, 0u64, false);
            let mut active_peers = 0usize;
            let mut checking = false;
            let mut checked_bytes = 0u64;
            let mut state = *t.state.lock().unwrap_or_else(|e| e.into_inner());
            // 元数据一到立刻回填 private（磁力阶段 is_private 可能是猜的/
            // 未知）：不回填的话 scrape 会把私有种子并进全局 tracker 泄漏。
            // file_list 同步补齐且剔除 BEP47 padding 文件。
            let metadata_known = handle.as_ref()
                .map(|h| h.with_metadata(|m| {
                    if m.info.private && !t.is_private.load(Ordering::SeqCst) {
                        t.is_private.store(true, Ordering::SeqCst);
                    }
                    if t.file_list.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                        let files: Vec<(String, u64)> = m.file_infos.iter()
                            .filter(|f| !f.attrs.padding)
                            .map(|f| (f.relative_filename.to_string_lossy().into_owned(), f.len))
                            .collect();
                        if !files.is_empty() {
                            *t.file_list.lock().unwrap_or_else(|e| e.into_inner()) = files;
                        }
                    }
                    true
                }).unwrap_or(false))
                .unwrap_or(false);
            if let Some(h) = &handle {
                if let Some(n) = h.name() {
                    *t.name.lock().unwrap_or_else(|e| e.into_inner()) = n;
                }
                let stats = h.stats();
                // 校验中：progress_bytes=已校验量，downloaded 用历史值、
                // 速度清零、不判完成，界面显示「正在校验已有数据 x%」
                let initializing = matches!(stats.state, librqbit::TorrentStatsState::Initializing);
                (downloaded, checked_bytes, checking) = torrent_progress_display(
                    initializing, stats.progress_bytes, downloaded);
                total = stats.total_bytes;
                uploaded = t.uploaded_bytes.load(Ordering::SeqCst).max(stats.uploaded_bytes);
                finished = stats.finished && !checking;
                if !checking {
                    if let Some(live) = &stats.live {
                        speed = live.download_speed.mbps * 1024.0 * 1024.0;
                        up_speed = live.upload_speed.mbps * 1024.0 * 1024.0;
                        active_peers = live.snapshot.peer_stats.live;
                    }
                }
                if finished && state == TaskState::Downloading {
                    state = TaskState::Done;
                    mark_done_torrent(t);
                }
            }
            let checking_percent = if checking && total > 0 {
                (checked_bytes.min(total) * 100 / total) as u64
            } else { 0 };
            // scrape 健康度（private/磁力未确认只问自带 tracker）
            let scrape = match task_info_hash(t) {
                Some(info_hash) => {
                    let own = t.task_trackers.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let global = effective_trackers(&settings);
                    let trackers = scrape_trackers(
                        t.is_private.load(Ordering::SeqCst), metadata_known, &own, &global);
                    if trackers.is_empty() {
                        serde_json::json!({"status": "unknown", "complete": null,
                            "incomplete": null, "downloaded": null,
                            "trackers_ok": 0, "updated_at": 0})
                    } else {
                        scrape_health(info_hash, trackers)
                    }
                }
                None => serde_json::json!({"status": "unknown", "complete": null,
                    "incomplete": null, "downloaded": null,
                    "trackers_ok": 0, "updated_at": 0}),
            };
            let torrent_category = {
                let c = t.category.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if c.is_empty() { settings.match_category(&t.name.lock().unwrap_or_else(|e| e.into_inner())).name } else { c }
            };
            serde_json::json!({
                "id": entry.id, "kind": "torrent", "url": t.url,
                "name": t.name.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "state": state.as_str(),
                "downloaded": downloaded, "total": total,
                "speed": speed, "up_speed": up_speed, "uploaded": uploaded,
                "eta": if speed > 0.0 && total > downloaded { ((total - downloaded) as f64 / speed) as u64 } else { 0 },
                "uuid": t.meta.uuid, "created_at": t.meta.created_at,
                "terminal_at": t.meta.terminal_at.load(Ordering::SeqCst),
                "note": t.meta.note.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "tags": t.meta.tags.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "desired_name": t.meta.desired_name.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "paused_by": t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "error_code": t.meta.error_code.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "has_headers": false,
                "is_private": t.is_private.load(Ordering::SeqCst),
                "has_webseeds": t.has_webseeds.load(Ordering::SeqCst),
                "webseeds_note": if t.has_webseeds.load(Ordering::SeqCst) { "含 webseed，当前未使用" } else { "" },
                "sensitive_link": t.is_private.load(Ordering::SeqCst) || url_has_secrets(&t.url),
                "seed_intent": t.seed_intent.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "seed_active_ms": t.seed_active_ms.load(Ordering::SeqCst),
                "seed_idle_ms": t.seed_idle_ms.load(Ordering::SeqCst),
                "only_files": t.only_files.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "file_list": t.file_list.lock().unwrap_or_else(|e| e.into_inner()).iter()
                    .map(|(n, sz)| serde_json::json!({"name": n, "size": sz})).collect::<Vec<_>>(),
                "probing_elapsed_sec": if state == TaskState::Probing && t.probe_started_at.load(Ordering::SeqCst) > 0 {
                    now_unix().saturating_sub(t.probe_started_at.load(Ordering::SeqCst)) } else { 0 },
                "tracker_count": t.task_trackers.lock().unwrap_or_else(|e| e.into_inner()).len(),
                "tracker_tiers": t.task_tracker_tiers.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "checking": checking,
                "checked_bytes": checked_bytes,
                "checking_percent": checking_percent,
                "scrape": scrape,
                "dht_enabled": settings.bt_dht
                    && private_gate(t.is_private.load(Ordering::SeqCst), metadata_known).dht,
                "pex_enabled": private_gate(t.is_private.load(Ordering::SeqCst), metadata_known).pex,
                "lsd_enabled": private_gate(t.is_private.load(Ordering::SeqCst), metadata_known).lsd,
                "peer_count": active_peers,
                "incognito": t.meta.incognito,
                "rev": t.meta.rev.load(Ordering::SeqCst),
                "error": if state == TaskState::Done { None } else { t.error.lock().unwrap_or_else(|e| e.into_inner()).clone() },
                "path": t.path.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "notice": if checking {
                    Some(format!("正在校验已有数据 {checking_percent}%，校验完自动继续。"))
                } else if finished && !t.seed_stopped.load(Ordering::SeqCst) {
                    Some("下完了，正在做种（上传分享）。不想做种可以暂停或删除任务。".to_string())
                } else if finished {
                    Some("下完了，已按做种设置停止做种。".to_string())
                } else { None },
                "elapsed_sec": t.clock.elapsed_secs(),
                "category": torrent_category,
                "finished_at": t.finished_at.load(Ordering::SeqCst),
                "seeding": finished && !t.seed_stopped.load(Ordering::SeqCst),
                "save_dir": t.save_dir.lock().unwrap_or_else(|e| e.into_inner()).clone(),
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
                "allowed": 0,
                "allowed_workers": 0,
                "conn_cap": 0,
                "cap_source": "none",
                "http_403": 0,
                "http_429": 0,
                "http_503": 0,
            })
        }
    }
}

fn json_response(v: serde_json::Value) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_vec(&v).unwrap_or_default();
    tiny_http::Response::from_data(body)
        .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap())
}
fn json_status(v: serde_json::Value, status: u16) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    json_response(v).with_status_code(status)
}

fn read_body(req: &mut tiny_http::Request) -> serde_json::Value {
    let mut buf = Vec::new();
    let _ = req.as_reader().take(10 * 1024 * 1024 + 1).read_to_end(&mut buf);
    if buf.len() > 10 * 1024 * 1024 {
        return serde_json::json!({"__too_large": true});
    }
    serde_json::from_str(&String::from_utf8_lossy(&buf)).unwrap_or(serde_json::json!({}))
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
        note: body["note"].as_str().unwrap_or("").chars().take(500).collect(),
        tags: body["tags"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default(),
        desired_name: body["desired_name"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        filename: body["filename"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        incognito: body["incognito"].as_bool().unwrap_or(false),
        auto_unzip: body["auto_unzip"].as_bool().unwrap_or(false),
        backup_urls: body["backup_urls"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default(),
        only_files: body["only_files"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as usize)).collect()).unwrap_or_default(),
        task_trackers: body["trackers"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default(),
        torrent_bytes: body["torrent_bytes_b64"].as_str().and_then(|b| base64_decode(b)),
        torrent_source: body["torrent_source"].as_str().unwrap_or("").to_string(),
        template_id: body["template_id"].as_str().unwrap_or("").to_string(),
    }
}
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut vals = Vec::new();
    for c in s.bytes() {
        let v = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, b'=' => break,
            b'\n' | b'\r' | b' ' => continue, _ => return None };
        vals.push(v);
    }
    let mut out = Vec::new();
    for ch in vals.chunks(4) {
        if ch.len() < 2 { return None; }
        out.push((ch[0] << 2) | (ch[1] >> 4));
        if ch.len() > 2 { out.push(((ch[1] & 15) << 4) | (ch[2] >> 2)); }
        if ch.len() > 3 { out.push(((ch[2] & 3) << 6) | ch[3]); }
    }
    Some(out)
}
fn base64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for ch in data.chunks(3) {
        let b = [ch[0], *ch.get(1).unwrap_or(&0), *ch.get(2).unwrap_or(&0)];
        out.push(T[(b[0] >> 2) as usize] as char);
        out.push(T[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if ch.len() > 1 { T[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
        out.push(if ch.len() > 2 { T[(b[2] & 63) as usize] as char } else { '=' });
    }
    out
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
fn new_uuid() -> String {
    // 无外部依赖的随机 uuid v4 形（时间+pid+计数器+系统随机源混杂后格式化）
    static CTR: AtomicU64 = AtomicU64::new(0);
    let n = CTR.fetch_add(1, Ordering::SeqCst);
    let mut seed = now_unix().wrapping_mul(0x9e3779b97f4a7c15)
        ^ (std::process::id() as u64).wrapping_mul(0xbf58476d1ce4e5b9) ^ n.wrapping_mul(0x94d049bb133111eb);
    {
        use std::io::Read as _;
        let mut b = [0u8; 8];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            if f.read_exact(&mut b).is_ok() { seed ^= u64::from_le_bytes(b); }
        }
    }
    let mut x = seed;
    let mut next = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x };
    let a = next(); let b = next();
    format!("{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (a >> 32) as u32, (a >> 16) as u16, (a & 0xfff) as u16,
        0x8000 | ((b >> 48) as u16 & 0x3fff), b & 0xffff_ffff_ffff)
}
fn meta_from_saved(st: &SavedTask) -> TaskMeta {
    let mut m = TaskMeta::new(st.uuid.clone(), st.created_at);
    m.terminal_at = AtomicU64::new(st.terminal_at);
    m.note = Mutex::new(st.note.clone());
    m.tags = Mutex::new(st.tags.clone());
    m.desired_name = Mutex::new(st.desired_name.clone());
    m.desired_dir = Mutex::new(st.desired_dir.clone());
    m.paused_by = Mutex::new(st.paused_by.clone());
    m.error_code = Mutex::new(st.error_code.clone());
    m.incognito = st.incognito; m.auto_unzip = st.auto_unzip;
    m.unzip_state = Mutex::new(st.unzip_state.clone());
    m.extra = Mutex::new(st.extra.clone());
    m
}
fn meta_from_opts(opts: &AddOptions) -> TaskMeta {
    let mut m = TaskMeta::new(String::new(), 0);
    m.note = Mutex::new(opts.note.clone());
    m.tags = Mutex::new(normalize_tags(&opts.tags).unwrap_or_default());
    m.desired_name = Mutex::new(opts.desired_name.clone().or_else(|| opts.filename.clone()));
    m.incognito = opts.incognito; m.auto_unzip = opts.auto_unzip;
    m
}
fn normalize_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t.trim().to_string();
        if t.is_empty() { continue; }
        if t.chars().count() > 20 { return Err("单个标签最多 20 个字。".into()); }
        if !out.contains(&t) { out.push(t); }
    }
    if out.len() > 10 { return Err("标签最多 10 个。".into()); }
    Ok(out)
}
/// tracker 有效列表：订阅层+手填层合并去重封顶 64（P1-26）；private 只用自带 announce。
fn effective_trackers(s: &Settings) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in s.bt_subscription_trackers.lines().chain(s.bt_user_trackers.lines()) {
        let l = line.trim().to_string();
        if !l.is_empty() && seen.insert(l.clone()) { out.push(l); }
        if out.len() >= 64 { break; }
    }
    out
}
/// 旧字段 bt_trackers 保存回写（A6）：界面读到的是合并后的有效列表
/// （订阅层+手填层镜像），整表发回时若原样写进手填层，订阅层会被
/// 复制进手填层、之后订阅更新删不掉旧的。核心侧先扣掉订阅层已有
/// 的行，剩下的才是手填层：原样回写=手填层不变；界面加一行=进
/// 手填层；界面删手填行=真删；删订阅行删不掉（订阅层归订阅更新管，
/// 这正是分层语义）。显式 bt_user_trackers 字段不走这里、原样落层。
fn apply_legacy_bt_trackers(s: &mut Settings, incoming_lines: &[String]) {
    let subscription: std::collections::HashSet<&str> = s.bt_subscription_trackers
        .lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    let mut seen = std::collections::HashSet::new();
    let user: Vec<&str> = incoming_lines.iter().map(|l| l.trim())
        .filter(|l| !l.is_empty() && !subscription.contains(l) && seen.insert(*l))
        .collect();
    s.bt_user_trackers = user.join("\n");
}
fn validate_tracker_lines(text: &str) -> (Vec<String>, Vec<String>) {
    let mut ok = Vec::new(); let mut bad = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() { continue; }
        let valid = (l.starts_with("udp://") || l.starts_with("http://") || l.starts_with("https://")
            || l.starts_with("ws://") || l.starts_with("wss://")) && l.len() <= 512;
        if valid { if !ok.contains(&l.to_string()) { ok.push(l.to_string()); } }
        else { bad.push(l.chars().take(80).collect()); }
    }
    (ok, bad)
}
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
    let ag = agent_timed_for_url(5, 15, url).map_err(|e| friendly_http_error(&e))?;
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
                    let mut s = app.settings.lock().unwrap_or_else(|e| e.into_inner());
                    let old: std::collections::HashSet<String> = s.bt_subscription_trackers.lines()
                        .map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
                    let new: std::collections::HashSet<String> = trackers.iter().cloned().collect();
                    let added = new.difference(&old).count();
                    let removed = old.difference(&new).count();
                    let unchanged = new.intersection(&old).count();
                    // 只覆盖订阅层，手填层永不被冲（P1-26）
                    s.bt_subscription_trackers = trackers.join("\n");
                    s.bt_trackers_updated_at = now_unix();
                    s.bt_trackers_source = url.to_string();
                    s.normalize();
                    save_settings(&s);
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



/// 带查询串的 HTTP(S) tracker（private 站 passkey 多在 ?passkey= 里）不能直喂引擎：
/// librqbit 8.1 announce 时 set_query 整体覆盖原查询串，passkey 被吞、PT 站直接拒
/// （2026-12-30 本地 mock 实测：announce 到达但 passkey 为空；scrape 自家实现保留）。
/// 绕法：喂引擎一个回环 relay 地址（路径里只有随机 id，不带 passkey），引擎 announce
/// 打到本地服务，relay 把原查询串与 announce 参数合并后转发、原样回响应。
/// 注册表只在内存（id 不可猜、Host 白名单照旧），原地址仍存任务/设置，不落 relay 映射。
fn tracker_relay_registry() -> &'static Mutex<std::collections::HashMap<String, String>> {
    static REG: OnceLock<Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}
/// BEP41 URLData 选项编码：类型 0x2 + 长度字节 + 数据，超 255 字节
/// 分片连续发（接收端拼接），末尾 EndOfOptions(0x0) 终止。
/// 数据是 announce URL 的 path+query（passkey 在 query 里）——只进
/// UDP 包发给 tracker 本身，不落盘、不进日志。
fn bep41_url_data_options(path_query: &str) -> Vec<u8> {
    let data = path_query.as_bytes();
    let mut out = Vec::with_capacity(data.len() + data.len() / 255 * 2 + 3);
    for chunk in data.chunks(255) {
        out.push(0x2);
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0x0); // EndOfOptions
    out
}
/// 给 UDP announce 包（BEP15，98 字节定长 + BEP41 选项区）附 URLData。
/// 非 announce 包（connect/scrape）、短包、已带选项区的包原样透传，
/// 不重复附、不乱改定长字段。
fn udp_announce_with_url_data(packet: &[u8], path_query: &str) -> Vec<u8> {
    let is_announce = packet.len() == 98
        && u32::from_be_bytes(packet[8..12].try_into().unwrap()) == 1;
    if !is_announce || path_query.is_empty() {
        return packet.to_vec();
    }
    let mut out = packet.to_vec();
    out.extend_from_slice(&bep41_url_data_options(path_query));
    out
}
/// UDP tracker 的 path+query（BEP41 URLData 内容）；无 query 返回 None
/// （公共 UDP tracker 不附 URLData，省包长也少暴露）。
fn udp_tracker_path_query(u: &url::Url) -> Option<String> {
    let q = u.query().filter(|q| !q.is_empty())?;
    let path = if u.path().is_empty() { "/" } else { u.path() };
    Some(format!("{path}?{q}"))
}
fn udp_relay_registry() -> &'static Mutex<std::collections::HashMap<String, u16>> {
    static REG: OnceLock<Mutex<std::collections::HashMap<String, u16>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}
/// 带 passkey 的 UDP tracker 不能直喂引擎：librqbit UDP announce 不带
/// BEP41 URLData，query 里的 passkey 被丢、私有站认不出用户。绕法同
/// HTTP relay：喂引擎回环 UDP 地址，本地 relay 转发时给 announce 包
/// 附 URLData(path+query)。原地址只存内存注册表，不落盘。
/// relay 线程随进程存活（每条带凭据 UDP tracker 一条，数量有界）；
/// 绑定失败回退原地址（旧行为：announce 不带 passkey）。
fn udp_tracker_relay_url(tracker: &str, u: &url::Url) -> Option<String> {
    let path_query = udp_tracker_path_query(u)?;
    {
        let reg = udp_relay_registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(port) = reg.get(tracker) {
            return Some(format!("udp://127.0.0.1:{port}/announce"));
        }
    }
    let host = u.host_str()?.to_string();
    let port = u.port().unwrap_or(80);
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").ok()?;
    let relay_port = sock.local_addr().ok()?.port();
    {
        let mut reg = udp_relay_registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = reg.get(tracker) {
            return Some(format!("udp://127.0.0.1:{existing}/announce"));
        }
        reg.insert(tracker.to_string(), relay_port);
    }
    std::thread::spawn(move || {
        use std::net::ToSocketAddrs;
        let upstream = match std::net::UdpSocket::bind("0.0.0.0:0") {
            Ok(s) => s,
            Err(_) => return,
        };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = upstream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut client: Option<std::net::SocketAddr> = None;
        let mut buf = [0u8; 4096];
        loop {
            // 引擎 → tracker：announce 包附 URLData，其余原样
            if let Ok((n, from)) = sock.recv_from(&mut buf) {
                client = Some(from);
                if let Ok(mut addrs) = (host.as_str(), port).to_socket_addrs() {
                    if let Some(addr) = addrs.next() {
                        let packet = udp_announce_with_url_data(&buf[..n], &path_query);
                        let _ = upstream.send_to(&packet, addr);
                    }
                }
            }
            // tracker → 引擎：原样回最近的引擎地址
            if let Ok((n, _)) = upstream.recv_from(&mut buf) {
                if let Some(c) = client {
                    let _ = sock.send_to(&buf[..n], c);
                }
            }
        }
    });
    Some(format!("udp://127.0.0.1:{relay_port}/announce"))
}
/// 喂引擎的 tracker 地址：http/https 带查询串 → HTTP relay；udp 带
/// 查询串（passkey）→ UDP relay 附 BEP41 URLData；其余原样。
fn engine_tracker_url(tracker: &str) -> String {
    let t = tracker.trim();
    let Ok(u) = url::Url::parse(t) else { return t.to_string() };
    if u.scheme() == "udp" {
        if let Some(relay) = udp_tracker_relay_url(t, &u) {
            return relay;
        }
        return t.to_string();
    }
    if !matches!(u.scheme(), "http" | "https")
        || u.query().map(|q| q.is_empty()).unwrap_or(true) {
        return t.to_string();
    }
    let mut reg = tracker_relay_registry().lock().unwrap_or_else(|e| e.into_inner());
    let id = match reg.iter().find(|(_, v)| v.as_str() == t) {
        Some((id, _)) => id.clone(),
        None => {
            let id = new_uuid();
            reg.insert(id.clone(), t.to_string());
            id
        }
    };
    format!("http://127.0.0.1:{}/tracker-relay/{}", CORE_PORT.load(Ordering::SeqCst), id)
}
fn engine_trackers(trackers: &[String]) -> Vec<String> {
    trackers.iter().map(|t| engine_tracker_url(t)).collect()
}
/// relay 转发目标：原查询串（passkey）+ 引擎 announce 参数合并。
/// 同名键以引擎参数为准（info_hash/peer_id 等不许被原串覆盖），原串独有键保留。
fn tracker_relay_target(original: &str, incoming_query: &str) -> Option<String> {
    let mut u = url::Url::parse(original).ok()?;
    let incoming_keys: Vec<&str> = incoming_query.split('&')
        .filter_map(|kv| kv.split('=').next()).filter(|k| !k.is_empty()).collect();
    let mut parts: Vec<String> = Vec::new();
    if !incoming_query.is_empty() { parts.push(incoming_query.to_string()); }
    if let Some(q) = u.query() {
        for kv in q.split('&').filter(|kv| !kv.is_empty()) {
            let key = kv.split('=').next().unwrap_or("");
            if !incoming_keys.contains(&key) { parts.push(kv.to_string()); }
        }
    }
    let merged = parts.join("&");
    u.set_query(if merged.is_empty() { None } else { Some(&merged) });
    Some(u.to_string())
}
/// BEP31 tracker 失败重试指示：failure 响应里的 "retry in"，
/// 整数=分钟数、字符串 "never"=别再试。封顶 24 小时防坏 tracker
/// 回天文数字把种子锁死；never 同样只冷却 24 小时（会话级禁用+
/// 到期自动恢复，不永久写死进种子）。
#[derive(Clone, Copy, PartialEq, Debug)]
enum TrackerRetry { AfterSecs(u64), Never }
fn parse_tracker_retry_in(data: &[u8]) -> Option<TrackerRetry> {
    let mut pos = 0;
    let root = bencode_parse(data, &mut pos, 0)?;
    match root.get("retry in")? {
        BVal::Int(n) if *n > 0 => Some(TrackerRetry::AfterSecs(
            (*n as u64).saturating_mul(60).min(24 * 3600))),
        BVal::Bytes(b) if b == b"never" => Some(TrackerRetry::Never),
        _ => None,
    }
}
fn tracker_retry_cooldown_secs(retry: TrackerRetry) -> u64 {
    match retry {
        TrackerRetry::AfterSecs(secs) => secs.min(24 * 3600),
        TrackerRetry::Never => 24 * 3600,
    }
}
/// relay 冷却表：key=relay id（随机串，不含 passkey），value=冷却截止
/// unix 秒。只在内存，passkey 本体不落盘、不进日志。
fn tracker_cooldown_registry() -> &'static Mutex<std::collections::HashMap<String, u64>> {
    static REG: OnceLock<Mutex<std::collections::HashMap<String, u64>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}
fn tracker_cooldown_remaining(id: &str, now: u64) -> u64 {
    tracker_cooldown_registry().lock().unwrap_or_else(|e| e.into_inner())
        .get(id).map(|until| until.saturating_sub(now)).unwrap_or(0)
}
fn tracker_note_retry_in(id: &str, data: &[u8], now: u64) -> Option<u64> {
    let secs = tracker_retry_cooldown_secs(parse_tracker_retry_in(data)?);
    tracker_cooldown_registry().lock().unwrap_or_else(|e| e.into_inner())
        .insert(id.to_string(), now + secs);
    Some(secs)
}
fn tracker_failure_body(reason: &str) -> Vec<u8> {
    format!("d14:failure reason{}:{}e", reason.len(), reason).into_bytes()
}
/// relay 请求处理（GET /tracker-relay/<id>?<announce 参数>）：转发并原样回响应。
/// 失败回 bencode failure reason，引擎日志能看到原因，不回 HTML 错误页。
fn handle_tracker_relay(req: tiny_http::Request, id: &str, incoming_query: &str) {
    let original = tracker_relay_registry().lock()
        .unwrap_or_else(|e| e.into_inner()).get(id).cloned();
    let Some(original) = original else {
        let _ = req.respond(tiny_http::Response::from_data(
            tracker_failure_body("unknown relay id")).with_status_code(404));
        return;
    };
    // BEP31 冷却期内不转发 announce（不计失败、不锤 tracker），
    // 回 failure reason + retry in 剩余分钟，引擎按自己的节奏再来
    let remaining = tracker_cooldown_remaining(id, now_unix());
    if remaining > 0 {
        let mins = (remaining + 59) / 60;
        let body = format!("d14:failure reason{}:tracker cooling down (BEP31)8:retry ini{}ee",
            "tracker cooling down (BEP31)".len(), mins);
        let _ = req.respond(tiny_http::Response::from_data(body.into_bytes())
            .with_status_code(200));
        return;
    }
    let Some(target) = tracker_relay_target(&original, incoming_query) else {
        let _ = req.respond(tiny_http::Response::from_data(
            tracker_failure_body("bad tracker url")).with_status_code(502));
        return;
    };
    let result = agent_timed_for_url(5, 15, &target).and_then(|ag| {
        ag.get(&target).header("User-Agent", ua_preset("blankdown").as_str())
            .header("Accept-Encoding", ACCEPT_ENCODING_IDENTITY).call()
    });
    match result {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let content_type = resp.headers().get("content-type")
                .and_then(|v| v.to_str().ok()).map(|s| s.to_string());
            let encodings = content_encodings(resp.headers());
            let raw = resp.into_body().into_reader();
            // relay 原样回引擎：能解的编码解开回明文 bencode，解不了原样透传
            let mut reader: Box<dyn Read + Send> =
                decode_reader(decodable_encoding(&encodings), raw);
            let mut data = Vec::new();
            if reader.by_ref().take(1024 * 1024).read_to_end(&mut data).is_err() {
                let _ = req.respond(tiny_http::Response::from_data(
                    tracker_failure_body("tracker response read failed")).with_status_code(502));
                return;
            }
            // BEP31：tracker 明说多久后再试就记冷却，后续 announce 先拦
            let _ = tracker_note_retry_in(id, &data, now_unix());
            let mut out = tiny_http::Response::from_data(data).with_status_code(status);
            if let Some(ct) = content_type {
                if let Ok(h) = tiny_http::Header::from_bytes(&b"Content-Type"[..], ct.as_bytes()) {
                    out = out.with_header(h);
                }
            }
            let _ = req.respond(out);
        }
        Err(e) => {
            // 错误文案脱敏：不带目标链接（passkey 在里面）
            let reason = friendly_http_error(&e);
            let _ = req.respond(tiny_http::Response::from_data(
                tracker_failure_body(&reason)).with_status_code(502));
        }
    }
}

/// bencode 值跨度 [start,end)：只定位不解析内容（info 字典原样保留，info_hash 不变）
fn bencode_span(data: &[u8], start: usize) -> Option<usize> {
    match *data.get(start)? {
        b'i' => {
            let end = data[start..].iter().position(|&c| c == b'e')? + start;
            Some(end + 1)
        }
        b'l' | b'd' => {
            let mut pos = start + 1;
            loop {
                match data.get(pos)? {
                    b'e' => return Some(pos + 1),
                    _ => pos = bencode_span(data, pos)?,
                }
            }
        }
        b'0'..=b'9' => {
            let colon = data[start..].iter().position(|&c| c == b':')? + start;
            let len: usize = std::str::from_utf8(&data[start..colon]).ok()?.parse().ok()?;
            let end = colon + 1 + len;
            if end <= data.len() { Some(end) } else { None }
        }
        _ => None,
    }
}
fn bencode_string_span(data: &[u8], start: usize) -> Option<(usize, String)> {
    let end = bencode_span(data, start)?;
    let colon = data[start..end].iter().position(|&c| c == b':')? + start;
    Some((end, String::from_utf8_lossy(&data[colon + 1..end]).into_owned()))
}
fn bencode_string(s: &str) -> Vec<u8> {
    let mut out = format!("{}:", s.len()).into_bytes();
    out.extend_from_slice(s.as_bytes());
    out
}
/// announce-list 值重写：tier 结构保留，带查询串的 tracker 换 relay
fn rewrite_announce_list(data: &[u8]) -> Option<Vec<u8>> {
    if data.first() != Some(&b'l') { return None; }
    let mut out = vec![b'l'];
    let mut pos = 1;
    while data.get(pos) != Some(&b'e') {
        if data.get(pos) == Some(&b'l') {
            out.push(b'l');
            pos += 1;
            while data.get(pos) != Some(&b'e') {
                let (end, url) = bencode_string_span(data, pos)?;
                out.extend_from_slice(&bencode_string(&engine_tracker_url(&url)));
                pos = end;
            }
            out.push(b'e');
            pos += 1;
        } else {
            let (end, url) = bencode_string_span(data, pos)?;
            out.extend_from_slice(&bencode_string(&engine_tracker_url(&url)));
            pos = end;
        }
    }
    out.push(b'e');
    Some(out)
}
/// 喂引擎的种子字节：顶层 announce/announce-list 里带查询串的 tracker 换 relay。
/// 必须改字节本身——引擎把元数据 announce 排在自定义 tracker 前，private 种子
/// 只取第一个 tracker，靠 AddTorrentOptions.trackers 追加 relay 抢不到位置
/// （2026-12-30 本地 mock 实测 private announce passkey 仍为空）。
/// info 字典及其余顶层键逐字节原样，info_hash 不变；解析不了回退原字节。
fn rewrite_torrent_announce(bytes: &[u8]) -> Vec<u8> {
    if bytes.first() != Some(&b'd') { return bytes.to_vec(); }
    let mut replacements: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    let mut pos = 1;
    while let Some(&c) = bytes.get(pos) {
        if c == b'e' { break; }
        let Some((key_end, key)) = bencode_string_span(bytes, pos) else {
            return bytes.to_vec();
        };
        let Some(val_end) = bencode_span(bytes, key_end) else {
            return bytes.to_vec();
        };
        match key.as_str() {
            "announce" => {
                if let Some((_, url)) = bencode_string_span(bytes, key_end) {
                    let relay = engine_tracker_url(&url);
                    if relay != url {
                        replacements.push((key_end, val_end, bencode_string(&relay)));
                    }
                }
            }
            "announce-list" => {
                if let Some(new_val) = rewrite_announce_list(&bytes[key_end..val_end]) {
                    if new_val != bytes[key_end..val_end] {
                        replacements.push((key_end, val_end, new_val));
                    }
                }
            }
            _ => {}
        }
        pos = val_end;
    }
    if replacements.is_empty() { return bytes.to_vec(); }
    let mut out = Vec::with_capacity(bytes.len());
    let mut last = 0;
    for (start, end, new_val) in replacements {
        out.extend_from_slice(&bytes[last..start]);
        out.extend_from_slice(&new_val);
        last = end;
    }
    out.extend_from_slice(&bytes[last..]);
    out
}
/// 喂引擎的磁力：tr= 里带查询串的 tracker 换 relay（任务存的原文不动）
fn rewrite_magnet_trackers(magnet: &str) -> String {
    let Some((head, query)) = magnet.split_once('?') else {
        return magnet.to_string();
    };
    let mut changed = false;
    let parts: Vec<String> = query.split('&').map(|kv| {
        if let Some(v) = kv.strip_prefix("tr=") {
            let decoded = percent_decode(v);
            let relay = engine_tracker_url(&decoded);
            if relay != decoded {
                changed = true;
                let mut enc = String::new();
                for b in relay.bytes() {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                        enc.push(b as char);
                    } else {
                        enc.push_str(&format!("%{b:02X}"));
                    }
                }
                return format!("tr={enc}");
            }
        }
        kv.to_string()
    }).collect();
    if changed { format!("{head}?{}", parts.join("&")) } else { magnet.to_string() }
}

/// 种子进度展示口径：引擎 Initializing（校验已有数据）时 progress_bytes
/// 是已校验字节、不是已下载量——downloaded 必须用历史值，校验进度单独报，
/// 否则界面显示「已下载」从 0 往上爬、像在重新下。
fn torrent_progress_display(initializing: bool, progress_bytes: u64,
                            cached_downloaded: u64) -> (u64, u64, bool) {
    if initializing {
        (cached_downloaded, progress_bytes, true)
    } else {
        (progress_bytes, progress_bytes, false)
    }
}
// ---------- Tracker scrape 健康度（BEP 48/BEP 15，应用层实现） ----------
// 不加入 swarm、只问 tracker 做种/下载中数。引擎 announce 节奏不动，
// 健康度一律走 scrape；失败指数退避+抖动，成功缓存 10 分钟。
// private 闸门：private 任务只许向种子自带 tracker scrape（保留 passkey），
// 磁力元数据未确认前同样只用自带 tr=，绝不把 infohash 泄给公开 tracker。
/// tracker 失败退避：首次 60 秒、每次翻倍、封顶 30 分钟，±20% 确定性抖动
/// 防多个种子同秒齐敲同一 tracker。seed 用 infohash/tracker 哈希错开。
fn tracker_backoff_secs(failures: u32, seed: u64) -> u64 {
    let base = 60u64.saturating_mul(1u64 << failures.saturating_sub(1).min(5)).min(1800);
    let mut x = seed ^ (failures as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 32;
    let pct = (x % 41) as i64 - 20; // -20..=+20
    ((base as i64) * (100 + pct) / 100).max(30) as u64
}
/// scrape 允许问的 tracker：private 或元数据未确认（磁力阶段）只用自带；
/// 确认非 private 后自带+全局合并去重，封顶 8 个防请求风暴。
fn scrape_trackers(private: bool, metadata_known: bool,
                   own: &[String], global: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let sources: &[&[String]] = if private_gate(private, metadata_known).global_trackers {
        &[own, global]
    } else {
        &[own]
    };
    for list in sources {
        for t in *list {
            let t = t.trim().to_string();
            if !t.is_empty() && seen.insert(t.clone()) {
                out.push(t);
            }
            if out.len() >= 8 {
                return out;
            }
        }
    }
    out
}
/// announce URL 派生 scrape URL：路径末段 announce→scrape（announce.php
/// 同理），保留查询串（private passkey 在里面），追加 info_hash 原始字节
/// 百分号编码。派生不了返回 None（不乱猜地址）。
fn scrape_url_for(announce: &str, info_hash: &[u8; 20]) -> Option<String> {
    let mut u = url::Url::parse(announce).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let path = u.path().to_string();
    let (dir, last) = match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path.as_str()),
    };
    if !last.contains("announce") {
        return None;
    }
    let new_path = format!("{dir}{}", last.replacen("announce", "scrape", 1));
    u.set_path(&new_path);
    let mut encoded = String::new();
    for b in info_hash {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            encoded.push(*b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    let query = match u.query() {
        Some(q) if !q.is_empty() => format!("{q}&info_hash={encoded}"),
        _ => format!("info_hash={encoded}"),
    };
    u.set_query(Some(&query));
    Some(u.to_string())
}
/// 解析 HTTP scrape bencode 响应：files{<infohash>:{complete,incomplete,downloaded}}。
fn parse_http_scrape(data: &[u8], info_hash: &[u8; 20]) -> Option<(u64, u64, u64)> {
    let mut pos = 0;
    let root = bencode_parse(data, &mut pos, 0)?;
    if root.get("failure reason").is_some() {
        return None;
    }
    let files = root.get("files")?;
    let key = String::from_utf8_lossy(info_hash).into_owned();
    let entry = files.get(&key).or_else(|| match files {
        BVal::Dict(d) if d.len() == 1 => Some(&d[0].1),
        _ => None,
    })?;
    let get = |k: &str| entry.get(k).and_then(|v| v.as_int()).unwrap_or(0).max(0) as u64;
    Some((get("complete"), get("incomplete"), get("downloaded")))
}
/// scrape 失败：msg 只进内部判定不展示；retry_after_secs 是 BEP31
/// "retry in" 换算的冷却（有则与本地退避取大，不短于 tracker 要求）。
struct ScrapeFailure { retry_after_secs: Option<u64> }
fn scrape_fail(retry_after_secs: Option<u64>) -> ScrapeFailure {
    ScrapeFailure { retry_after_secs }
}
fn http_scrape(announce: &str, info_hash: &[u8; 20]) -> Result<(u64, u64, u64), ScrapeFailure> {
    let url = scrape_url_for(announce, info_hash)
        .ok_or_else(|| scrape_fail(None))?;
    let ag = agent_timed_for_url(5, 8, &url).map_err(|_| scrape_fail(None))?;
    let resp = ag.get(&url).header("User-Agent", ua_preset("blankdown").as_str())
        .header("Accept-Encoding", ACCEPT_ENCODING_IDENTITY).call()
        .map_err(|_| scrape_fail(None))?;
    if resp.status().as_u16() >= 400 {
        // 429/503 的 Retry-After 同样作冷却下限
        return Err(scrape_fail(retry_after_secs(resp.headers())));
    }
    let encodings = content_encodings(resp.headers());
    let raw = resp.into_body().into_reader();
    let mut reader: Box<dyn Read + Send> = match decodable_encoding(&encodings) {
        Some(enc) => decode_reader(Some(enc), raw),
        None if encodings.is_empty() => decode_reader(None, raw),
        None => return Err(scrape_fail(None)),
    };
    let mut data = Vec::new();
    reader.by_ref().take(256 * 1024).read_to_end(&mut data)
        .map_err(|_| scrape_fail(None))?;
    // BEP31：failure 响应带 retry in 时把冷却带回 scrape_health
    parse_http_scrape(&data, info_hash).ok_or_else(|| scrape_fail(
        parse_tracker_retry_in(&data).map(tracker_retry_cooldown_secs)))
}
/// UDP scrape（BEP 15）：connect 后 action=2，响应每种子 12 字节
/// （complete/downloaded/incomplete 三个 u32）。校验 action+transaction_id。
fn udp_scrape(announce: &str, info_hash: &[u8; 20]) -> Result<(u64, u64, u64), ScrapeFailure> {
    use std::net::ToSocketAddrs;
    let u = url::Url::parse(announce).map_err(|_| scrape_fail(None))?;
    let host = u.host_str().ok_or_else(|| scrape_fail(None))?;
    let port = u.port().unwrap_or(80);
    let addr = (host, port).to_socket_addrs()
        .map_err(|_| scrape_fail(None))?.next()
        .ok_or_else(|| scrape_fail(None))?;
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|_| scrape_fail(None))?;
    sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
    sock.set_write_timeout(Some(Duration::from_secs(5))).ok();
    sock.connect(addr).map_err(|_| scrape_fail(None))?;
    let txn: u32 = (now_unix() as u32) ^ (std::process::id() << 8) ^ (info_hash[0] as u32);
    let mut connect = Vec::with_capacity(16);
    connect.extend_from_slice(&0x0000_0417_2710_1980u64.to_be_bytes());
    connect.extend_from_slice(&0u32.to_be_bytes()); // action=connect
    connect.extend_from_slice(&txn.to_be_bytes());
    sock.send(&connect).map_err(|_| scrape_fail(None))?;
    let mut buf = [0u8; 2048];
    let n = sock.recv(&mut buf).map_err(|_| scrape_fail(None))?;
    if n < 16 || u32::from_be_bytes(buf[0..4].try_into().unwrap()) != 0
        || u32::from_be_bytes(buf[4..8].try_into().unwrap()) != txn {
        return Err(scrape_fail(None));
    }
    let conn_id = &buf[8..16];
    let mut scrape = Vec::with_capacity(36);
    scrape.extend_from_slice(conn_id);
    scrape.extend_from_slice(&2u32.to_be_bytes()); // action=scrape
    scrape.extend_from_slice(&txn.to_be_bytes());
    scrape.extend_from_slice(info_hash);
    sock.send(&scrape).map_err(|_| scrape_fail(None))?;
    let n = sock.recv(&mut buf).map_err(|_| scrape_fail(None))?;
    if n < 20 || u32::from_be_bytes(buf[0..4].try_into().unwrap()) != 2
        || u32::from_be_bytes(buf[4..8].try_into().unwrap()) != txn {
        return Err(scrape_fail(None));
    }
    let complete = u32::from_be_bytes(buf[8..12].try_into().unwrap()) as u64;
    let downloaded = u32::from_be_bytes(buf[12..16].try_into().unwrap()) as u64;
    let incomplete = u32::from_be_bytes(buf[16..20].try_into().unwrap()) as u64;
    Ok((complete, incomplete, downloaded))
}
fn scrape_one(tracker: &str, info_hash: &[u8; 20]) -> Result<(u64, u64, u64), ScrapeFailure> {
    let lower = tracker.to_ascii_lowercase();
    if lower.starts_with("udp://") {
        udp_scrape(tracker, info_hash)
    } else if lower.starts_with("http://") || lower.starts_with("https://") {
        http_scrape(tracker, info_hash)
    } else {
        Err(scrape_fail(None))
    }
}
#[derive(Clone, Default)]
struct ScrapeCacheEntry {
    complete: u64,
    incomplete: u64,
    downloaded: u64,
    trackers_ok: usize,
    updated_at: u64,   // 0=从未成功
    next_retry_at: u64,
    failures: u32,
    in_flight: bool,
}
fn scrape_cache() -> &'static Mutex<std::collections::HashMap<String, ScrapeCacheEntry>> {
    static CACHE: OnceLock<Mutex<std::collections::HashMap<String, ScrapeCacheEntry>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}
/// 健康度（非阻塞）：缓存新鲜直接回；到期才后台查（in_flight 防风暴，
/// 失败按 tracker_backoff_secs 退避）。多 tracker 取最大值不求和
/// （同一 peer 向多个 tracker announce，求和虚高）。
fn scrape_health(info_hash: [u8; 20], trackers: Vec<String>) -> serde_json::Value {
    let key: String = info_hash.iter().map(|b| format!("{b:02x}")).collect();
    let now = now_unix();
    let entry = {
        let mut cache = scrape_cache().lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 512 {
            cache.retain(|_, e| e.in_flight || now.saturating_sub(e.updated_at) < 3600);
        }
        let e = cache.entry(key.clone()).or_default();
        if !trackers.is_empty() && !e.in_flight && now >= e.next_retry_at {
            e.in_flight = true;
            let key2 = key.clone();
            std::thread::spawn(move || {
                let (tx, rx) = std::sync::mpsc::channel::<Result<(u64, u64, u64), Option<u64>>>();
                for t in &trackers {
                    let tx = tx.clone();
                    let t = t.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(scrape_one(&t, &info_hash)
                            .map_err(|e| e.retry_after_secs));
                    });
                }
                drop(tx);
                let (mut complete, mut incomplete, mut downloaded, mut ok) = (0u64, 0u64, 0u64, 0usize);
                let mut retry_floor = 0u64;
                for r in rx {
                    match r {
                        Ok((c, i, d)) => {
                            complete = complete.max(c);
                            incomplete = incomplete.max(i);
                            downloaded = downloaded.max(d);
                            ok += 1;
                        }
                        // BEP31 retry in / Retry-After：冷却下限取最大
                        Err(Some(secs)) => retry_floor = retry_floor.max(secs),
                        Err(None) => {}
                    }
                }
                let now = now_unix();
                let mut cache = scrape_cache().lock().unwrap_or_else(|e| e.into_inner());
                if let Some(e) = cache.get_mut(&key2) {
                    e.in_flight = false;
                    if ok > 0 {
                        e.complete = complete;
                        e.incomplete = incomplete;
                        e.downloaded = downloaded;
                        e.trackers_ok = ok;
                        e.updated_at = now;
                        e.failures = 0;
                        e.next_retry_at = now + 600; // 成功缓存 10 分钟
                    } else {
                        e.failures = e.failures.saturating_add(1);
                        let seed = u64::from_le_bytes(info_hash[..8].try_into().unwrap());
                        // 本地退避与 tracker 要求的冷却取大，不抢跑
                        e.next_retry_at = now + tracker_backoff_secs(e.failures, seed)
                            .max(retry_floor);
                    }
                }
            });
        }
        e.clone()
    };
    if entry.updated_at == 0 {
        return serde_json::json!({"status": if entry.in_flight { "checking" } else { "unknown" },
            "complete": null, "incomplete": null, "downloaded": null,
            "trackers_ok": 0, "updated_at": 0});
    }
    serde_json::json!({"status": "ok", "complete": entry.complete,
        "incomplete": entry.incomplete, "downloaded": entry.downloaded,
        "trackers_ok": entry.trackers_ok, "updated_at": entry.updated_at,
        "cold": entry.complete == 0})
}
/// 任务 infohash：引擎 handle 优先；磁力阶段从 btih 解析（hex/base32）。
fn task_info_hash(t: &TorrentTask) -> Option<[u8; 20]> {
    if let Some(h) = t.handle.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return Some(h.info_hash().0);
    }
    let clean = sanitize_magnet(&t.url).ok()?;
    for part in clean.split('&') {
        let part = part.strip_prefix("magnet:?").unwrap_or(part);
        if let Some(hash) = part.strip_prefix("xt=urn:btih:") {
            if hash.len() == 40 {
                let mut out = [0u8; 20];
                for i in 0..20 {
                    out[i] = u8::from_str_radix(&hash[i * 2..i * 2 + 2], 16).ok()?;
                }
                return Some(out);
            }
            if hash.len() == 32 {
                let bytes = base32_decode(hash)?;
                return bytes.try_into().ok();
            }
        }
    }
    None
}

// ---------- 守护/代理/测速/导入预览/数据管理（核心侧） ----------
#[derive(Clone, Copy, PartialEq, Debug)]
enum GuardAction { Allow, PauseDownloads, PauseSeeding, PauseAll }
fn guard_decide(metered: bool, battery_percent: u64, charging: bool, settings: &Settings) -> GuardAction {
    // 计费网络口径（P0-16 推荐）：按计费而非字面 WiFi；低电量 0=关。
    // 做种真默认（P0-15）：计费网络默认暂停做种，不依赖「计费暂停下载」
    // 开关——仅 WiFi 关着切到移动数据，做种照样烧流量，必须默认停；
    // 用户显式打开 guard_seed_on_metered（允许计费做种）才放行。
    let low_battery = settings.low_battery_stop && !charging
        && settings.low_battery_percent > 0 && battery_percent <= settings.low_battery_percent;
    let metered_block_downloads = metered && settings.guard_metered_pause;
    let metered_block_seeding = metered && !settings.guard_seed_on_metered;
    match (low_battery || metered_block_downloads, metered_block_seeding) {
        (true, true) => GuardAction::PauseAll,
        (true, false) => GuardAction::PauseDownloads,
        (false, true) => GuardAction::PauseSeeding,
        (false, false) => GuardAction::Allow,
    }
}
fn apply_guard(metered: bool, battery_percent: u64, charging: bool) -> serde_json::Value {
    let settings = current_settings();
    let action = guard_decide(metered, battery_percent, charging, &settings);
    let mut paused = 0usize;
    if action != GuardAction::Allow {
        let pause_downloads = matches!(action, GuardAction::PauseDownloads | GuardAction::PauseAll);
        let pause_seeding = matches!(action, GuardAction::PauseSeeding | GuardAction::PauseAll);
        let ids: Vec<u64> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| {
            match &e.kind {
                TaskKind::Http(t) => (pause_downloads
                    && matches!(*t.state.lock().unwrap_or_else(|e| e.into_inner()),
                        TaskState::Downloading | TaskState::Probing)).then_some(e.id),
                TaskKind::Torrent(t) => {
                    let st = *t.state.lock().unwrap_or_else(|e| e.into_inner());
                    let seeding = st == TaskState::Done && !t.seed_stopped.load(Ordering::SeqCst);
                    ((pause_downloads && matches!(st, TaskState::Downloading | TaskState::Probing))
                        || (pause_seeding && seeding)).then_some(e.id)
                }
            }
        }).collect();
        for id in ids {
            pause_task_source(id, if metered { "guard_metered" } else { "guard_battery" });
            paused += 1;
        }
    }
    // 条件恢复（回不计费/充电）：只恢复守护自己暂停的任务，
    // 手动暂停（paused_by=manual）绝不擅自拉起
    let mut resumed = 0usize;
    if action == GuardAction::Allow {
        let ids: Vec<u64> = app().tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| {
            let (paused_by, resumable) = match &e.kind {
                TaskKind::Http(t) => (t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                    *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Paused),
                TaskKind::Torrent(t) => (t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                    *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Paused
                    || (*t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Done
                        && t.seed_stopped.load(Ordering::SeqCst))),
            };
            (paused_by.starts_with("guard_") && resumable).then_some(e.id)
        }).collect();
        for id in ids {
            if let Some(entry) = find_task(id) {
                match &entry.kind {
                    TaskKind::Http(t) => *t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = String::new(),
                    TaskKind::Torrent(t) => *t.meta.paused_by.lock().unwrap_or_else(|e| e.into_inner()) = String::new(),
                }
            }
            resume_task_inner(id, false);
            resumed += 1;
        }
    }
    serde_json::json!({"ok": true, "action": format!("{action:?}"), "paused": paused, "resumed": resumed})
}
/// proxy_test 探活对象（A10 契约）：请求体带 proxy_url 字段（含空串）
/// 测输入框当前值——空串=测直连、非空=测这个代理，一次性不落盘；
/// 字段缺失（或 null）才测已保存值（手动优先、留空读系统环境代理）。
/// 返回 (代理地址, 来源)；地址为空表示直连。
fn proxy_test_target(body: &serde_json::Value, saved: &str) -> (String, &'static str) {
    match body.get("proxy_url") {
        Some(serde_json::Value::String(v)) => {
            let v = v.trim().to_string();
            if v.is_empty() { (String::new(), "direct") } else { (v, "input") }
        }
        _ => effective_proxy(saved),
    }
}
fn proxy_test(body: &serde_json::Value) -> serde_json::Value {
    let settings = current_settings();
    let (effective, source) = proxy_test_target(body, &settings.proxy_url);
    let started = Instant::now();
    let ms = |started: Instant| started.elapsed().as_millis() as u64;
    if let Err(e) = parse_proxy_url(&effective) {
        return serde_json::json!({"ok": false, "source": source, "error": e, "ms": ms(started)});
    }
    // 验活：经指定代理（或直连）HEAD 一个稳定小目标，只验连通不带用户数据；
    // 耗时字段统一 ms（安卓侧按此读）。
    match agent_timed_with_proxy(5, 8, &effective, 10) {
        Ok(ag) => match ag.head("https://example.com/").call() {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status == 407 {
                    serde_json::json!({"ok": false, "source": source, "status": status,
                        "error": "代理要求认证（407），检查代理用户名密码。", "ms": ms(started)})
                } else {
                    serde_json::json!({"ok": true, "source": source, "status": status,
                        "message": if effective.is_empty() { "直连正常。" } else { "代理连通。" },
                        "ms": ms(started)})
                }
            }
            Err(e) => serde_json::json!({"ok": false, "source": source,
                "error": friendly_http_error(&e), "ms": ms(started)}),
        },
        Err(e) => serde_json::json!({"ok": false, "source": source,
            "error": friendly_http_error(&e), "ms": ms(started)}),
    }
}
fn speed_test(url: &str, budget_mb: u64) -> Result<serde_json::Value, String> {
    let url = &normalize_http_url(url);
    // 两阶段测速（P2-38）：单连接 4MB + 8 连接各 2MB，预算封顶，结果不写 host_conn_caps
    let budget = budget_mb.clamp(5, 200) * 1024 * 1024;
    let measure = |conns: usize, bytes: u64| -> f64 {
        let started = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel::<u64>();
        for i in 0..conns {
            let tx = tx.clone(); let url = url.to_string();
            std::thread::spawn(move || {
                let mut got = 0u64;
                if let Ok(ag) = agent_timed_for_url(5, 20, &url) {
                    let start = i as u64 * bytes;
                    if let Ok(resp) = ag.get(&url)
                        .header("Accept-Encoding", ACCEPT_ENCODING_IDENTITY)
                        .header("Range", format!("bytes={}-{}", start, start + bytes - 1)).call() {
                        // 压缩/multipart 响应不计速（字节数不是文件字节）
                        let encoded = !content_encodings(resp.headers()).is_empty()
                            || is_multipart_byteranges(resp.headers().get("content-type")
                                .and_then(|v| v.to_str().ok()));
                        if encoded { let _ = tx.send(0); return; }
                        let mut reader = resp.into_body().into_reader();
                        let mut buf = vec![0u8; 64 * 1024];
                        while got < bytes {
                            match reader.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => got += n as u64,
                                Err(_) => break,
                            }
                        }
                    }
                }
                let _ = tx.send(got);
            });
        }
        drop(tx);
        let total: u64 = rx.iter().sum();
        total as f64 / started.elapsed().as_secs_f64().max(0.001)
    };
    let single = measure(1, (budget / 4).min(4 * 1024 * 1024));
    let multi = measure(8, (budget / 16).min(2 * 1024 * 1024));
    Ok(serde_json::json!({"ok": true, "single_bps": single as u64, "multi_bps": multi as u64,
        "budget_mb": budget_mb.clamp(5, 200), "note": "测速结果只展示，不自动改连接上限。"}))
}
fn import_preview(text: &str) -> serde_json::Value {
    // 唯一导入解析器（P1-19）：上限 500 条/2MB，逐条分类
    if text.len() > 2 * 1024 * 1024 {
        return serde_json::json!({"ok": false, "error": "导入文本太大（超过 2MB）。"});
    }
    let links = parse_import_links(text);
    let truncated = links.len() > 500;
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for link in links.into_iter().take(500) {
        let key = link_dedup_key(&link);
        let kind = if link.to_lowercase().starts_with("magnet:") { "magnet" }
            else if is_torrent_link(&link) { "torrent" } else { "http" };
        let (valid, error) = if !seen.insert(key) {
            (false, "导入列表里重复了。".to_string())
        } else if valid_download_link(&link) {
            (true, String::new())
        } else {
            (false, "链接格式不对或不支持。".to_string())
        };
        items.push(serde_json::json!({"url": link, "kind": kind, "valid": valid,
            "error": error, "sensitive": url_has_secrets(&link)}));
    }
    serde_json::json!({"ok": true, "items": items, "truncated": truncated,
        "valid_count": items.iter().filter(|i| i["valid"].as_bool().unwrap_or(false)).count()})
}
fn data_usage() -> serde_json::Value {
    let dir = data_dir();
    let mut files = Vec::new();
    let mut total = 0u64;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    total += m.len();
                    files.push(serde_json::json!({"name": e.file_name().to_string_lossy(),
                        "bytes": m.len(), "actual": actual_disk_bytes(&e.path())}));
                }
            }
        }
    }
    let settings = current_settings();
    let dl_dir = PathBuf::from(&settings.download_dir);
    serde_json::json!({"ok": true, "data_dir_bytes": total, "files": files,
        "download_dir_free": free_space_bytes(&dl_dir),
        "stats": load_stats()})
}
fn data_cleanup(level: &str) -> serde_json::Value {
    // L1 日志/journal 截断；L2 坏文件隔离副本/旧 bak（P1-52，不叫清理缓存）
    let mut removed = 0usize; let mut freed = 0u64;
    if let Ok(rd) = std::fs::read_dir(data_dir()) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let hit = match level {
                "l1" => name.ends_with(".log") || name == "liubai-journal.jsonl",
                "l2" => name.contains(".bad.") || name.ends_with(".bak") || name.contains(".tmp."),
                _ => false,
            };
            if hit {
                freed += e.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(e.path()).is_ok() { removed += 1; }
            }
        }
    }
    serde_json::json!({"ok": true, "level": level, "removed": removed, "freed": freed})
}
fn orphan_scan() -> serde_json::Value {
    // L3 孤儿回收预览（P2-42）：下载目录里无任务引用的 .part/sidecar
    let settings = current_settings();
    let referenced: std::collections::HashSet<String> = snapshot_saved_tasks().iter()
        .filter_map(|t| t.part_path.clone()).collect();
    let mut orphans = Vec::new();
    let mut dirs = vec![PathBuf::from(&settings.download_dir)];
    for cat in &settings.categories { dirs.push(settings.category_dir(cat)); }
    for dir in dirs {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if (name.contains(".part") || name.contains(".liubai."))
                    && !referenced.contains(&e.path().to_string_lossy().into_owned()) {
                    orphans.push(serde_json::json!({"path": e.path().to_string_lossy(),
                        "bytes": e.metadata().map(|m| m.len()).unwrap_or(0)}));
                }
            }
        }
    }
    serde_json::json!({"ok": true, "orphans": orphans})
}
fn integrity_patrol(full_hash: bool) -> serde_json::Value {
    // L0/L2 巡检（P1-51/P2-41）：missing/changed/unverified 分开报
    let mut report = Vec::new();
    for e in app().tasks.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        if let TaskKind::Http(t) = &e.kind {
            if *t.state.lock().unwrap_or_else(|e| e.into_inner()) != TaskState::Done { continue; }
            let mut status = integrity_status_http(t);
            if full_hash && status != "missing" {
                if let Some(p) = t.path.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    if let Ok(hex) = sha256_file(&p) {
                        let baseline = t.hash_sha256.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        status = match baseline {
                            Some(b) if b == hex => "ok".into(),
                            Some(_) => "changed".into(),
                            None => {
                                *t.hash_sha256.lock().unwrap_or_else(|e| e.into_inner()) = Some(hex);
                                "ok".into()
                            }
                        };
                        *t.integrity_status.lock().unwrap_or_else(|e| e.into_inner()) = status.clone();
                    }
                }
            }
            report.push(serde_json::json!({"id": e.id, "status": status}));
        }
    }
    save_tasks();
    serde_json::json!({"ok": true, "report": report})
}
fn adaptive_shadow_report() -> serde_json::Value {
    // 影子模式（P2-35）：只算建议不执行，聚合不记 URL/host
    let settings = current_settings();
    let active = active_download_count();
    let suggestion = if active >= settings.max_concurrent {
        "并发已满，建议维持"
    } else if active == 0 {
        "无活跃任务，建议维持"
    } else {
        "有余量，可考虑提高并发（影子建议，未执行）"
    };
    serde_json::json!({"ok": true, "shadow": settings.adaptive_shadow,
        "active": active, "max_concurrent": settings.max_concurrent,
        "suggestion": suggestion})
}
fn migrate_dir_preview(new_dir: &str) -> serde_json::Value {
    let mut items = Vec::new();
    let mut total_bytes = 0u64;
    for e in app().tasks.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        let path = match &e.kind {
            TaskKind::Http(t) => t.path.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            TaskKind::Torrent(t) => t.path.lock().unwrap_or_else(|e| e.into_inner()).clone().map(PathBuf::from),
        };
        if let Some(p) = path {
            if p.exists() {
                let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                total_bytes += bytes;
                let target = Path::new(new_dir).join(rough_name_of(&p));
                items.push(serde_json::json!({"id": e.id, "from": p.to_string_lossy(),
                    "to": target.to_string_lossy(), "bytes": bytes,
                    "conflict": target.exists()}));
            }
        }
    }
    serde_json::json!({"ok": true, "items": items, "total_bytes": total_bytes,
        "free": free_space_bytes(Path::new(new_dir))})
}
fn migrate_dir_execute(new_dir: &str) -> Result<serde_json::Value, String> {
    std::fs::create_dir_all(new_dir).map_err(|e| errno_message(&e))?;
    // 目录试写探针
    let probe_file = Path::new(new_dir).join(".liubai-write-probe");
    std::fs::write(&probe_file, b"ok").map_err(|e| format!("新目录写不了：{}", errno_message(&e)))?;
    let _ = std::fs::remove_file(&probe_file);
    let preview = migrate_dir_preview(new_dir);
    if let Some(free) = preview["free"].as_u64() {
        if free < preview["total_bytes"].as_u64().unwrap_or(0) {
            return Err("新目录空间不够，没迁移。".into());
        }
    }
    let (mut moved, mut skipped) = (0usize, 0usize);
    for item in preview["items"].as_array().cloned().unwrap_or_default() {
        if item["conflict"].as_bool().unwrap_or(false) { skipped += 1; continue; }
        let from = PathBuf::from(item["from"].as_str().unwrap_or(""));
        let to = PathBuf::from(item["to"].as_str().unwrap_or(""));
        journal_append("migrate_prepare", item["id"].as_u64().unwrap_or(0), &to.to_string_lossy());
        match copy_deliver(item["id"].as_u64().unwrap_or(0), &from, &to, false) {
            Ok(_) => {
                if let Some(entry) = find_task(item["id"].as_u64().unwrap_or(0)) {
                    match &entry.kind {
                        TaskKind::Http(t) => *t.path.lock().unwrap_or_else(|e| e.into_inner()) = Some(to.clone()),
                        TaskKind::Torrent(t) => {
                            *t.path.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(to.to_string_lossy().into_owned());
                            *t.save_dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(new_dir.to_string());
                        }
                    }
                }
                moved += 1;
            }
            Err(_) => skipped += 1,
        }
    }
    save_tasks();
    Ok(serde_json::json!({"ok": true, "moved": moved, "skipped": skipped}))
}

fn handle_request(req: tiny_http::Request) {
    install_panic_hook();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        handle_request_inner(req);
    }));
    if result.is_err() {
        eprintln!("[BlankDown] 请求处理 panic 已隔离，服务继续");
        journal_append("panic_isolated", 0, "http");
    }
}
fn host_allowed(host: Option<&str>) -> bool {
    // DNS rebinding 防线：本地服务只认回环 Host，缺失 Host 也拒（HTTP/1.1 必带）
    let Some(h) = host else { return false };
    let h = h.trim().to_ascii_lowercase();
    let name = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.split(':').next().unwrap_or("")
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}
fn handle_request_inner(mut req: tiny_http::Request) {
    let app = app();
    let url = req.url().to_string();
    let method = req.method().as_str().to_string();
    let path = url.split('?').next().unwrap_or("/").to_string();
    let host_header = req.headers().iter()
        .find(|h| h.field.to_string().eq_ignore_ascii_case("host"))
        .map(|h| h.value.as_str().to_string());
    if !host_allowed(host_header.as_deref()) {
        let _ = req.respond(tiny_http::Response::empty(421));
        return;
    }
    // tracker relay：引擎 announce 不带 token，靠路径随机 id + Host 白名单；
    // 只转发注册过的带 passkey tracker，id 不对回 failure reason（见 engine_tracker_url）
    if method == "GET" {
        if let Some(id) = path.strip_prefix("/tracker-relay/") {
            if !id.is_empty() && !id.contains('/') {
                let query = url.split_once('?').map(|(_, q)| q.to_string()).unwrap_or_default();
                handle_tracker_relay(req, id, &query);
                return;
            }
        }
    }
    // 鉴权：只认安卓原生层（无 Origin）+ core token 请求头；
    // 带 Origin 的网页/扩展请求一律拒，不再有桌面网页界面与浏览器扩展入口。
    let has_origin = req.headers().iter()
        .any(|h| h.field.to_string().eq_ignore_ascii_case("origin"));
    if has_origin {
        let _ = req.respond(json_status(serde_json::json!({"ok": false, "error": "未授权"}), 403));
        return;
    }
    if path.starts_with("/api") {
        let given = req.headers().iter()
            .find(|h| h.field.to_string().eq_ignore_ascii_case("x-blankdown-token"))
            .map(|h| h.value.as_str().to_string())
            .unwrap_or_default();
        if !token_matches(&given) {
            let _ = req.respond(json_status(serde_json::json!({"ok": false, "error": "未授权"}), 401));
            return;
        }
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/api/tasks") => {
            let entries: Vec<Arc<TaskEntry>> = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let settings = current_settings();
            let light = url.contains("light=1");
            let tasks: Vec<_> = entries.iter().map(|t| {
                let mut v = task_json_with(t, &settings);
                if light {
                    if let Some(obj) = v.as_object_mut() {
                        obj.remove("seg_detail");
                        obj.remove("file_list");
                    }
                }
                v
            }).collect();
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
            if body["preview"].as_bool().unwrap_or(false) {
                let text = body["text"].as_str().unwrap_or("");
                let _ = req.respond(json_response(import_preview(text)));
                return;
            }
            if body["__too_large"].as_bool().unwrap_or(false) {
                let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": "导入内容太大（超过 10MB）。"})));
                return;
            }
            let opts = parse_add_options(&body);
            let mut added: Vec<u64> = Vec::new();
            let mut skipped: Vec<serde_json::Value> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for link in links.into_iter().take(500) {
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
            let body = read_body(&mut req);
            if body["__too_large"].as_bool().unwrap_or(false) {
                let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": "备份文件太大（超过 10MB）。"})));
                return;
            }
            if body["preview"].as_bool().unwrap_or(false) {
                match backup_preview(&body) {
                    Ok(v) => { let _ = req.respond(json_response(v)); }
                    Err(e) => { let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e}))); }
                }
                return;
            }
            let mode = body["mode"].as_str().unwrap_or("merge");
            match import_backup_mode(&body, mode) {
                Ok(v) => { let _ = req.respond(json_response(v)); }
                Err(e) => { let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e}))); }
            }
        }
        ("POST", "/api/backup/undo") => {
            match undo_import() {
                Ok(v) => { let _ = req.respond(json_response(v)); }
                Err(e) => { let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e}))); }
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
        ("GET", "/api/settings") => {
            let s = app.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut disk = s.clone();
            let has_pw = proxy_url_without_password(&s.proxy_url) != s.proxy_url;
            disk.proxy_url = proxy_url_without_password(&s.proxy_url);
            let mut v = serde_json::to_value(&disk).unwrap();
            v["proxy_password_saved"] = serde_json::json!(has_pw);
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
                let mut s = app.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
                if let Some(v) = body["bt_trackers"].as_str() {
                    let (ok_lines, bad) = validate_tracker_lines(v);
                    if !bad.is_empty() {
                        err = Some(format!("Tracker 有 {} 行格式不对，没保存：{}", bad.len(), bad.join("；")));
                    } else {
                        // 扣订阅层再落手填层，防合并列表污染分层（A6）
                        apply_legacy_bt_trackers(&mut s, &ok_lines);
                    }
                }
                if let Some(v) = body["bt_user_trackers"].as_str() {
                    let (ok_lines, bad) = validate_tracker_lines(v);
                    if !bad.is_empty() { err = Some(format!("Tracker 有 {} 行格式不对，没保存。", bad.len())); }
                    else { s.bt_user_trackers = ok_lines.join("\n"); }
                }
                if let Some(v) = body["bt_seed_idle_mins"].as_u64() { s.bt_seed_idle_mins = v; }
                if let Some(v) = body["max_seeding_tasks"].as_u64() { s.max_seeding_tasks = v as usize; }
                if let Some(v) = body["night_speed_limit_kbps"].as_u64() { s.night_speed_limit_kbps = v; }
                if let Some(v) = body["night_start_min"].as_u64() { s.night_start_min = v; }
                if let Some(v) = body["night_end_min"].as_u64() { s.night_end_min = v; }
                if let Some(v) = body["tz_offset_mins"].as_i64() { s.tz_offset_mins = v; }
                if let Some(v) = body["adaptive_shadow"].as_bool() { s.adaptive_shadow = v; }
                if let Some(v) = body["domain_stats_enabled"].as_bool() { s.domain_stats_enabled = v; }
                if let Some(v) = body["auto_unzip_default"].as_bool() { s.auto_unzip_default = v; }
                if let Some(v) = body["guard_metered_pause"].as_bool() { s.guard_metered_pause = v; }
                if let Some(v) = body["guard_seed_on_metered"].as_bool() { s.guard_seed_on_metered = v; }
                if let Some(arr) = body["templates"].as_array() {
                    s.templates = arr.iter().filter_map(|t| serde_json::from_value::<TaskTemplate>(t.clone()).ok()).collect();
                }
                if let Some(v) = body["segment_mode"].as_str() { s.segment_mode = v.to_string(); }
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
                if let Some(v) = body["mirror_enabled"].as_bool() { s.mirror_enabled = v; }
                if let Some(v) = body["mirror_rules"].as_str() { s.mirror_rules = v.chars().take(65536).collect(); }
                if let Some(v) = body["mirror_preset_enabled"].as_bool() { s.mirror_preset_enabled = v; }
                if let Some(v) = body["global_conn_limit"].as_u64() { s.global_conn_limit = v as usize; }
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
                            is_fallback: item["is_fallback"].as_bool().unwrap_or(false),
                            extra: Default::default(),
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
                if let Some(v) = body["proxy_url_runtime_only"].as_bool() {
                    s.proxy_url_runtime_only = v;
                }
                if let Some(v) = body["proxy_url"].as_str() {
                    let v = v.trim().to_string();
                    match parse_proxy_url(&v) {
                        Ok(_) => s.proxy_url = v,
                        Err(e) => err = Some(e),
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
                    match save_settings_result(&s) {
                        Ok(()) => *app.settings.lock().unwrap_or_else(|e| e.into_inner()) = s,
                        Err(e) => err = Some(e),
                    }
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
        ("POST", "/api/tasks/batch") => {
            let body = read_body(&mut req);
            let action = body["action"].as_str().unwrap_or("");
            let ids: Vec<u64> = body["ids"].as_array().map(|a| a.iter()
                .filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
            let mut results = Vec::new();
            for id in ids {
                let r = match action {
                    "pause" => { pause_task(id); serde_json::json!({"id": id, "ok": true}) }
                    "resume" => { resume_task(id); serde_json::json!({"id": id, "ok": true}) }
                    "delete" => match delete_task_opts(id, body["delete_file"].as_bool().unwrap_or(false)) {
                        Ok(_) => serde_json::json!({"id": id, "ok": true}),
                        Err(e) => serde_json::json!({"id": id, "ok": false, "error": e}),
                    },
                    _ => serde_json::json!({"id": id, "ok": false, "error": "未知批量动作"}),
                };
                results.push(r);
            }
            save_tasks();
            let _ = req.respond(json_response(serde_json::json!({"ok": true, "results": results})));
        }
        ("POST", "/api/tasks/reorder") => {
            let body = read_body(&mut req);
            let ids: Vec<u64> = body["ids"].as_array().map(|a| a.iter()
                .filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
            let _ = req.respond(json_response(reorder_tasks(&ids)));
        }
        ("GET", "/api/stats") => {
            let _ = req.respond(json_response(serde_json::json!({"ok": true, "stats": load_stats()})));
        }
        ("POST", "/api/stats/clear-domains") => {
            let mut st = load_stats();
            st["domains"] = serde_json::json!({});
            let _ = atomic_write(&stats_path(), &st.to_string());
            let _ = req.respond(json_response(serde_json::json!({"ok": true})));
        }
        ("GET", "/api/data/usage") => {
            let _ = req.respond(json_response(data_usage()));
        }
        ("POST", "/api/data/cleanup") => {
            let body = read_body(&mut req);
            let _ = req.respond(json_response(data_cleanup(body["level"].as_str().unwrap_or("l1"))));
        }
        ("GET", "/api/data/orphans") => {
            let _ = req.respond(json_response(orphan_scan()));
        }
        ("POST", "/api/guard/apply") => {
            let body = read_body(&mut req);
            let _ = req.respond(json_response(apply_guard(
                body["metered"].as_bool().unwrap_or(false),
                body["battery_percent"].as_u64().unwrap_or(100),
                body["charging"].as_bool().unwrap_or(false))));
        }
        ("POST", "/api/proxy/test") => {
            // 读请求体 proxy_url 测输入框值（空串=直连、缺失=已保存值），不落盘
            let body = read_body(&mut req);
            let _ = req.respond(json_response(proxy_test(&body)));
        }
        ("POST", "/api/speed-test") => {
            let body = read_body(&mut req);
            match speed_test(body["url"].as_str().unwrap_or(""), body["budget_mb"].as_u64().unwrap_or(50)) {
                Ok(v) => { let _ = req.respond(json_response(v)); }
                Err(e) => { let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e}))); }
            }
        }
        ("POST", "/api/integrity/patrol") => {
            let body = read_body(&mut req);
            let _ = req.respond(json_response(integrity_patrol(body["full_hash"].as_bool().unwrap_or(false))));
        }
        ("GET", "/api/adaptive/report") => {
            let _ = req.respond(json_response(adaptive_shadow_report()));
        }
        ("POST", "/api/migrate-dir") => {
            let body = read_body(&mut req);
            let dir = body["dir"].as_str().unwrap_or("");
            if body["preview"].as_bool().unwrap_or(false) {
                let _ = req.respond(json_response(migrate_dir_preview(dir)));
            } else {
                match migrate_dir_execute(dir) {
                    Ok(v) => { let _ = req.respond(json_response(v)); }
                    Err(e) => { let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e}))); }
                }
            }
        }
        ("POST", "/api/tasks/clear-done") => {
            // 只清记录，文件保留；body {"include_error":true} 连失败记录一起清
            let body = read_body(&mut req);
            let include_error = body["include_error"].as_bool().unwrap_or(false);
            // 清理已完成种子先停做种，再删记录
            let seeding: Vec<Arc<TorrentTask>> = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| match &e.kind {
                TaskKind::Torrent(t) if *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Done
                    || (include_error && *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Error) => Some(t.clone()),
                _ => None,
            }).collect();
            for t in &seeding {
                stop_torrent_engine(t);
            }
            let before = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).len();
            app.tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|e| {
                let state = match &e.kind {
                    TaskKind::Http(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()),
                    TaskKind::Torrent(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()),
                };
                state != TaskState::Done && !(include_error && state == TaskState::Error)
            });
            let removed = before - app.tasks.lock().unwrap_or_else(|e| e.into_inner()).len();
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
            let pending = app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let notice = app.clipboard_notice.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let _ = req.respond(json_response(serde_json::json!({"pending": pending, "notice": notice})));
        }
        ("POST", "/api/clipboard/dismiss") => {
            // 忽略/添加后记住这条内容，剪贴板里还是它时不再反复弹
            if let Some(p) = app.clipboard_pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
                remember_dismissed(&p);
            }
            *app.clipboard_notice.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let seen = app.clipboard_seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
            if method == "GET" && parts.len() == 4 && parts[1] == "api" && parts[2] == "task" {
                if let Ok(id) = parts[3].parse::<u64>() {
                    if let Some(entry) = find_task(id) {
                        let v = task_json_with(&entry, &current_settings());
                        let _ = req.respond(json_response(serde_json::json!({"ok": true, "task": v})));
                        return;
                    }
                }
            }
            if method == "POST" && parts.len() == 5 && parts[1] == "api" && parts[2] == "task" {
                if let Ok(id) = parts[3].parse::<u64>() {
                    let mut ok = true;
                    // note/note-tags 两条都认（A5，安卓现发 note）
                    match canonical_task_action(parts[4]) {
                        "pause" => pause_task(id),
                        "resume" => resume_task(id),
                        "delete" => {
                            let body = read_body(&mut req);
                            match delete_task_opts(id, body["delete_file"].as_bool().unwrap_or(false)) {
                                Ok(v) => { let _ = req.respond(json_response(v)); return; }
                                Err(e) => {
                                    let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e})));
                                    return;
                                }
                            }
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
                        "clone" => {
                            match clone_task(id) {
                                Ok(new_id) => {
                                    let _ = req.respond(json_response(serde_json::json!({"ok": true, "id": new_id})));
                                    return;
                                }
                                Err(e) => {
                                    let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e})));
                                    return;
                                }
                            }
                        }
                        "locate-part" | "locate-done" | "replace-url" | "note-tags" | "boost" | "unzip" => {
                            let body = read_body(&mut req);
                            let r = match canonical_task_action(parts[4]) {
                                "locate-part" => locate_part(id, body["path"].as_str().unwrap_or("")),
                                "locate-done" => locate_done(id, body["path"].as_str().unwrap_or("")),
                                "replace-url" => replace_url(id, body["url"].as_str().unwrap_or("")),
                                "note-tags" => set_note_tags(id, body["note"].as_str().unwrap_or(""),
                                    &body["tags"].as_array().map(|a| a.iter()
                                        .filter_map(|x| x.as_str().map(|t| t.to_string())).collect::<Vec<_>>())
                                        .unwrap_or_default()),
                                "boost" => boost_task(id, body["mins"].as_u64().unwrap_or(10)),
                                _ => {
                                    match find_task(id) {
                                        Some(entry) => {
                                            let path = match &entry.kind {
                                                TaskKind::Http(t) => t.path.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                                                TaskKind::Torrent(t) => t.path.lock().unwrap_or_else(|e| e.into_inner()).clone().map(PathBuf::from),
                                            };
                                            match path {
                                                Some(p) => auto_unzip_file(&p)
                                                    .map(|n| serde_json::json!({"ok": true, "files": n})),
                                                None => Err("任务还没有文件。".into()),
                                            }
                                        }
                                        None => Err("任务不存在。".into()),
                                    }
                                }
                            };
                            match r {
                                Ok(v) => { let _ = req.respond(json_response(v)); }
                                Err(e) => { let _ = req.respond(json_response(serde_json::json!({"ok": false, "error": e}))); }
                            }
                            return;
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

/// 启动服务（阻塞）。安卓原生层经 JNI 启动。
pub fn run_server() {
    // 重复 nativeStart（Activity 重建）不重复起服务、不漂移端口
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.load(Ordering::SeqCst) {
        return;
    }
    install_panic_hook();
    let _ = rustls::crypto::ring::default_provider().install_default();
    let _ = core_token(); // 启动生成 token 写 core-token.txt，安卓侧读同一文件
    let app = app();
    let _ = std::fs::create_dir_all(&app.settings.lock().unwrap_or_else(|e| e.into_inner()).download_dir);
    // 旧版浏览器扩展配对令牌作废并清掉，不留可用的扩展凭据
    let _ = std::fs::remove_file(data_dir().join("ext-tokens.json"));
    let _ = std::fs::remove_file(data_dir().join("ext-tokens.json.bak"));
    // 任务历史定期落盘：强杀/断电也不丢（最多丢几秒进度）
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(3));
        let _ = std::panic::catch_unwind(|| {
            save_tasks();
            seed_policy_tick();
            auto_clean_done();
            scheduled_tick();
            network_retry_tick();
            global_limit_tick();
        });
    });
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
    STARTED.store(true, Ordering::SeqCst); // bind 成功后才置位（P0-13）
    if let tiny_http::ListenAddr::IP(addr) = server.server_addr() {
        CORE_PORT.store(addr.port() as u64, Ordering::SeqCst);
        let _ = std::fs::write(data_dir().join("core-port.txt"), addr.port().to_string());
    }
    // 启动时自动继续未完成（设置开启时）：只续已暂停的，失败的不自动重试
    if current_settings().resume_on_start {
        let seed_enabled = current_settings().bt_seed_enabled;
        let ids: Vec<u64> = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|e| {
            let resume = match &e.kind {
                TaskKind::Http(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Paused,
                // 已完成种子重启后继续做种（设置允许时）
                TaskKind::Torrent(t) => *t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Paused
                    || (*t.state.lock().unwrap_or_else(|e| e.into_inner()) == TaskState::Done && seed_enabled),
            };
            if resume { Some(e.id) } else { None }
        }).collect();
        for id in ids {
            resume_task(id);
        }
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
            let mut s = app.settings.lock().unwrap_or_else(|e| e.into_inner());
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
            is_fallback: false, extra: Default::default(),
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
        // skip 且大小确切一致（3 字节）：返回已有文件
        match resolve_target(&dir, "a.zip", "https://example.com/a.zip", Some(3), "skip") {
            Target::Skip(p) => assert_eq!(p, dir.join("a.zip")),
            Target::Path(_) => panic!("skip 应返回 Skip"),
        }
        // A1：总大小未知（None/0）不许 skip，改名下，绝不凭同名丢新文件
        for total in [None, Some(0)] {
            match resolve_target(&dir, "a.zip", "https://example.com/a.zip", total, "skip") {
                Target::Path(p) => assert_ne!(p, dir.join("a.zip")),
                Target::Skip(_) => panic!("总大小未知不许 skip"),
            }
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
        s.categories.insert(0, Category { name: "大文件".into(), extensions: vec!["iso".into()], dir: "/mnt/big".into(), is_fallback: false, extra: Default::default() });
        s.categories.insert(1, Category { name: "游戏".into(), extensions: vec!["pak".into()], dir: "games".into(), is_fallback: false, extra: Default::default() });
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
            active_ms: 3000, finished_at: 0, save_dir: Some("/tmp/x".into()), save_dir_pinned: false,
            speed_limit_kbps: 512, scheduled_at: 9999999999,
            hash_sha256: None, auto_retry_count: 2,
            expected_sha256: Some("a".repeat(64)), category: "压缩包".into(),
            part_path: Some("/tmp/x/a.zip.part.7".into()),
            validator_value: Some("\"v1\"".into()), validator_is_etag: true, validator_restarts: 1,
            ..Default::default()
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
        assert_eq!(retry_delay_secs(2, 3), 8); // 指数退避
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
                assert_eq!(*t.state.lock().unwrap_or_else(|e| e.into_inner()), TaskState::Paused);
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
                assert_eq!(*t.state.lock().unwrap_or_else(|e| e.into_inner()), TaskState::Scheduled);
                assert_eq!(t.scheduled_at.load(Ordering::SeqCst), 9999999999);
            }
            _ => panic!("应为直链任务"),
        }
        // 定时状态但没时间（坏数据）恢复为暂停，不永远等
        st.scheduled_at = 0;
        let entry = entry_from_saved(st, None);
        match &entry.kind {
            TaskKind::Http(t) => assert_eq!(*t.state.lock().unwrap_or_else(|e| e.into_inner()), TaskState::Paused),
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
        assert_eq!(smart_next_allowed(20, 8, 32, false, 50.0, Some(100.0)), 15); // 掉速回退一档
        // 涨速照常往上限爬、封顶 32
        assert_eq!(smart_next_allowed(8, 8, 32, false, 200.0, Some(100.0)), 10); // 温和探测 +1/4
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
        // Retry-After：秒数+HTTP-date 都认，三档分流（P0-11）
        let mut h = ureq::http::HeaderMap::new();
        h.insert("retry-after", "7".parse().unwrap());
        assert_eq!(retry_after_secs(&h), Some(7));
        h.insert("retry-after", "3600".parse().unwrap());
        assert_eq!(retry_after_secs(&h), Some(3600));
        assert_eq!(retry_after_tier(60), RetryTier::Sleep);
        assert_eq!(retry_after_tier(3600), RetryTier::Suspend);
        assert_eq!(retry_after_tier(3601), RetryTier::Manual);
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT", 1445412420), Some(60));
        assert_eq!(retry_after_secs(&ureq::http::HeaderMap::new()), None);
        // Retry-After 是下限不是替代：等待 = max(本地退避, RA) 再三档分流。
        // RA 给小值不压短本地退避（旧版 RA=1 就只等 1 秒抢跑）
        assert_eq!(effective_retry_wait_secs(60, Some(1)), 60);
        assert_eq!(effective_retry_wait_secs(retry_delay_secs(30, 10), Some(1)), 60);
        assert_eq!(retry_after_tier(effective_retry_wait_secs(60, Some(1))), RetryTier::Sleep);
        // RA 大于本地退避时按 RA 等；跨档边界按实际等待判
        assert_eq!(effective_retry_wait_secs(2, Some(30)), 30);
        assert_eq!(effective_retry_wait_secs(60, Some(61)), 61);
        assert_eq!(retry_after_tier(effective_retry_wait_secs(60, Some(61))), RetryTier::Suspend);
        assert_eq!(retry_after_tier(effective_retry_wait_secs(60, Some(3601))), RetryTier::Manual);
        // 间隔设 0 本地立刻重试，但 RA 下限仍生效；RA=0 不压短本地退避
        assert_eq!(effective_retry_wait_secs(retry_delay_secs(0, 5), Some(5)), 5);
        assert_eq!(effective_retry_wait_secs(60, Some(0)), 60);
        // 无 RA 只看本地退避
        assert_eq!(effective_retry_wait_secs(8, None), 8);
        assert_eq!(effective_retry_wait_secs(0, None), 0);
        // 403 限连接毫秒版同一规则：本地 1–4 秒与 RA 取大
        assert_eq!(effective_retry_wait_ms(4000, Some(1)), 4000);
        assert_eq!(effective_retry_wait_ms(1000, Some(30)), 30_000);
        assert_eq!(effective_retry_wait_ms(4000, None), 4000);
        assert_eq!(retry_after_tier(effective_retry_wait_ms(4000, Some(61)).div_ceil(1000)),
            RetryTier::Suspend);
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
        assert_eq!(initial_segments(4 * mb, 8, "smart", 32), 16);
        assert_eq!(initial_segments(64 * mb, 8, "smart", 32), 16);
        // v0.2.20 段数解绑：段数=线程上限2倍封顶64，连接探测放行
        assert_eq!(initial_segments(13_520_412, 32, "smart", 32), 51);
        assert_eq!(initial_segments(64 * mb, 128, "smart", 32), 64);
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
        s.categories.insert(0, Category { name: "x".into(), extensions: vec!["bin".into()], dir: "../../etc".into(), is_fallback: false, extra: Default::default() });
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
        // 纯 v2（btmh 1220+64hex 本身格式对）引擎下不了，校验层明确拒
        assert!(!valid_download_link("magnet:?xt=urn:btmh:1220abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123"));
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
        let actual = finalize_part(1, &part, &dir.join("b.zip"), "https://example.com/b.zip", Some(3), "rename").unwrap();
        assert_ne!(actual, dir.join("b.zip"));
        assert_eq!(std::fs::read(dir.join("b.zip")).unwrap(), b"old");
        assert_eq!(std::fs::read(&actual).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_skip_compare_total_uses_part_len() {
        let dir = temp_dir("a1-skip");
        let part = dir.join("f.zip.part.7");
        std::fs::write(&part, b"1234567").unwrap();
        // 已知总长用总长；未知用 part 实际长度比已有文件
        assert_eq!(skip_compare_total(99, &part), Some(99));
        assert_eq!(skip_compare_total(0, &part), Some(7));
        // part 不在/为空：没有证据，不许 skip
        assert_eq!(skip_compare_total(0, &dir.join("nope.part")), None);
        std::fs::write(dir.join("empty.part"), b"").unwrap();
        assert_eq!(skip_compare_total(0, &dir.join("empty.part")), None);
        // 完成时同名旧文件与 part 等长才 skip，不等长改名交付新副本
        std::fs::write(dir.join("f.zip"), b"oldold!").unwrap();
        match resolve_target(&dir, "f.zip", "https://example.com/f.zip",
            skip_compare_total(0, &part), "skip") {
            Target::Skip(_) => {}
            Target::Path(_) => panic!("等长应 skip"),
        }
        std::fs::write(dir.join("g.zip"), b"short").unwrap();
        match resolve_target(&dir, "g.zip", "https://example.com/g.zip",
            skip_compare_total(0, &part), "skip") {
            Target::Path(p) => assert_ne!(p, dir.join("g.zip")),
            Target::Skip(_) => panic!("不等长不许 skip（会删新 part）"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a2_deliver_tmp_name_unique_per_task() {
        // 同秒连取也不重名，且带任务 id 可辨认
        let a = deliver_tmp_name(42);
        let b = deliver_tmp_name(42);
        let c = deliver_tmp_name(43);
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(a.contains("-42-") && c.contains("-43-"));
        // 两任务同目录交付互不踩踏、无临时残留
        let dir = temp_dir("a2-deliver");
        let p1 = dir.join("x.part.1"); std::fs::write(&p1, b"one").unwrap();
        let p2 = dir.join("y.part.2"); std::fs::write(&p2, b"two!").unwrap();
        copy_deliver(1, &p1, &dir.join("x.bin"), false).unwrap();
        copy_deliver(2, &p2, &dir.join("y.bin"), false).unwrap();
        assert_eq!(std::fs::read(dir.join("x.bin")).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.join("y.bin")).unwrap(), b"two!");
        assert!(!std::fs::read_dir(&dir).unwrap()
            .any(|e| e.unwrap().file_name().to_string_lossy().contains("liubai-deliver")));
        // 非 overwrite 目标已存在：报错且旧文件原样、新 part 保留
        let p3 = dir.join("z.part.3"); std::fs::write(&p3, b"new").unwrap();
        assert!(copy_deliver(3, &p3, &dir.join("x.bin"), false).is_err());
        assert_eq!(std::fs::read(dir.join("x.bin")).unwrap(), b"one");
        assert!(p3.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a3_load_json_with_bak_recovers() {
        let dir = temp_dir("a3-bak");
        let path = dir.join("liubai-tasks.json");
        // 主文件损坏、.bak 完好：从 .bak 恢复（旧版直接空表）
        std::fs::write(&path, b"{broken").unwrap();
        std::fs::write(dir.join("liubai-tasks.json.bak"), b"{\"tasks\":[1]}").unwrap();
        match load_json_with_bak(&path) {
            JsonLoad::Bak(v) => assert_eq!(v["tasks"][0], 1),
            _ => panic!("应从 .bak 恢复"),
        }
        // 主文件完好：用主文件，不看 .bak
        std::fs::write(&path, b"{\"tasks\":[2]}").unwrap();
        match load_json_with_bak(&path) {
            JsonLoad::Main(v) => assert_eq!(v["tasks"][0], 2),
            _ => panic!("应读主文件"),
        }
        // 主文件为空（崩溃窗口）也回落 .bak
        std::fs::write(&path, b"").unwrap();
        assert!(matches!(load_json_with_bak(&path), JsonLoad::Bak(_)));
        // 两边都坏：Corrupt（调用方隔离+空表）；都不存在：Missing
        std::fs::write(dir.join("liubai-tasks.json.bak"), b"nope").unwrap();
        assert!(matches!(load_json_with_bak(&path), JsonLoad::Corrupt));
        assert!(matches!(load_json_with_bak(&dir.join("none.json")), JsonLoad::Missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a4_redirect_strips_sensitive_headers_cross_host() {
        let headers = vec![
            ("Authorization".to_string(), "Bearer x".to_string()),
            ("Cookie".to_string(), "session=abc".to_string()),
            ("X-Api-Key".to_string(), "k".to_string()),
            ("Referer".to_string(), "https://a.example.com/".to_string()),
            ("Accept-Language".to_string(), "zh".to_string()),
        ];
        // 同 host（含尾点/大小写差异）：全保留
        let same = filter_headers_for_hop(&headers,
            "https://a.example.com/f.zip", "https://A.example.com./cdn/f.zip");
        assert_eq!(same.len(), headers.len());
        // 跨 host：凭据全剥，非凭据保留
        let cross = filter_headers_for_hop(&headers,
            "https://a.example.com/f.zip", "https://cdn.other.net/f.zip");
        let names: Vec<&str> = cross.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["Referer", "Accept-Language"]);
        // https→http 同 host 降级也剥
        let down = filter_headers_for_hop(&headers,
            "https://a.example.com/f.zip", "http://a.example.com/f.zip");
        assert!(!down.iter().any(|(k, _)| k == "Cookie"));
        // 跳回原 host 不恢复已剥的凭据（状态化过滤）
        let back = filter_headers_for_hop(&cross,
            "https://cdn.other.net/f.zip", "https://a.example.com/f.zip");
        assert!(!back.iter().any(|(k, _)| is_sensitive_header(k)));
    }

    #[test]
    fn note_route_contract() {
        // A5 契约：安卓 CoreApi 现发 note，核心 note-tags 也保留，两条都通
        assert_eq!(canonical_task_action("note"), "note-tags");
        assert_eq!(canonical_task_action("note-tags"), "note-tags");
        assert_eq!(canonical_task_action("pause"), "pause");
    }

    #[test]
    fn a6_legacy_trackers_do_not_pollute_user_layer() {
        let mut s = Settings::default();
        s.bt_subscription_trackers = "udp://sub1:1337\nudp://sub2:1337".into();
        s.bt_user_trackers = "udp://mine:1337".into();
        s.normalize();
        let effective = s.bt_trackers.clone();
        // 界面把合并列表原样发回：手填层不变，订阅层不进手填层
        let lines: Vec<String> = effective.lines().map(|l| l.to_string()).collect();
        apply_legacy_bt_trackers(&mut s, &lines);
        assert_eq!(s.bt_user_trackers, "udp://mine:1337");
        // 界面在合并列表上加一行：新行进手填层，订阅行仍不进
        let mut lines2 = lines.clone();
        lines2.push("udp://added:1337".into());
        apply_legacy_bt_trackers(&mut s, &lines2);
        assert_eq!(s.bt_user_trackers, "udp://mine:1337\nudp://added:1337");
        // 界面删掉手填行：真删；订阅层原样
        apply_legacy_bt_trackers(&mut s, &["udp://sub1:1337".to_string()]);
        assert_eq!(s.bt_user_trackers, "");
        assert!(s.bt_subscription_trackers.contains("sub1"));
    }

    #[test]
    fn a13_deleted_fake_switches_stripped_from_old_settings() {
        // 旧设置文件带假开关字段：能读（serde 兼容），normalize 后清掉，
        // 再序列化不再出现；功能本体（智能测速判定）不受影响
        let v: serde_json::Value = serde_json::from_str(
            r#"{"ua_speed_test":true,"integrity_patrol_mode":2,"threads":4}"#).unwrap();
        let mut s = settings_from_value(&v);
        s.normalize();
        let out = serde_json::to_value(&s).unwrap();
        assert!(out.get("ua_speed_test").is_none());
        assert!(out.get("integrity_patrol_mode").is_none());
        assert_eq!(out["threads"], 4);
    }

    #[test]
    fn b8_dup_blocks_paused_and_verifies_done_files() {
        // Paused 纳入拦截（回传已有 id 给继续出口），Error 放行重下
        assert!(dup_blocks(TaskState::Paused, false));
        assert!(dup_blocks(TaskState::Downloading, false));
        assert!(!dup_blocks(TaskState::Error, false));
        assert!(dup_blocks(TaskState::Done, true));
        assert!(!dup_blocks(TaskState::Done, false));
        let dir = temp_dir("b8-dup");
        // 直链 Done 比大小：截断/同名空文件不算下过
        let f = dir.join("a.zip");
        std::fs::write(&f, b"12345").unwrap();
        assert!(http_done_file_ok(Some(&f), 5));
        assert!(!http_done_file_ok(Some(&f), 999));
        assert!(http_done_file_ok(Some(&f), 0)); // 总长未知只验存在
        assert!(!http_done_file_ok(Some(&dir.join("gone.zip")), 5));
        assert!(!http_done_file_ok(None, 5));
        // 种子 Done 验 path 存在：目录/文件都行，删了放行
        let sub = dir.join("movie");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(torrent_done_file_ok(Some(sub.to_str().unwrap())));
        assert!(torrent_done_file_ok(Some(f.to_str().unwrap())));
        assert!(!torrent_done_file_ok(Some(dir.join("gone").to_str().unwrap())));
        assert!(!torrent_done_file_ok(None));
        assert!(!torrent_done_file_ok(Some("")));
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
    fn sidecar_parse_with_bak_recovers_corrupt_main() {
        // sidecar 恢复走 parse 校验回落 .bak：主文件损坏但非空时
        // 旧版 read_with_bak 只判非空、拿坏文本解析失败后永不回落，
        // 断点账本整份丢弃。主备都坏才返回 None（当新任务）。
        let dir = temp_dir("sidecar-bak");
        let path = sidecar_path_for(&dir.join("a.zip"), 7);
        let bak = dir.join("a.zip.liubai.7.json.bak");
        let good = r#"{"version":1,"task_id":7,"target_name":"a.zip","url":"https://example.com/a.zip","total":1000,"segments":[[0,1000,400]]}"#;
        std::fs::write(&bak, good).unwrap();
        // 主文件损坏非空：回落 .bak 账本
        std::fs::write(&path, "{broken sidecar").unwrap();
        let sc: Sidecar = parse_with_bak(&path).unwrap();
        assert_eq!(sc.total, 1000);
        assert_eq!(sc.segments, vec![(0, 1000, 400)]);
        // 主文件是合法 JSON 但不是 Sidecar 形状：同样回落 .bak
        std::fs::write(&path, r#"{"url":123}"#).unwrap();
        let sc: Sidecar = parse_with_bak(&path).unwrap();
        assert_eq!(sc.total, 1000);
        // 主文件完好：用主文件，不看 .bak
        std::fs::write(&path, r#"{"url":"https://example.com/a.zip","total":2000,"segments":[[0,2000,900]]}"#).unwrap();
        let sc: Sidecar = parse_with_bak(&path).unwrap();
        assert_eq!(sc.total, 2000);
        assert_eq!(sc.segments, vec![(0, 2000, 900)]);
        // 主文件缺失（原子写崩溃窗口）：回落 .bak
        std::fs::remove_file(&path).unwrap();
        let sc: Sidecar = parse_with_bak(&path).unwrap();
        assert_eq!(sc.total, 1000);
        // 主、备都损坏：None
        std::fs::write(&path, "corrupt").unwrap();
        std::fs::write(&bak, "also corrupt").unwrap();
        assert!(parse_with_bak::<Sidecar>(&path).is_none());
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
    fn expected_hash_normalize() {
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
            active_ms: 1000, finished_at: 123, save_dir: Some("/tmp/dl".into()), save_dir_pinned: true,
            speed_limit_kbps: 64, scheduled_at: 0, hash_sha256: None, auto_retry_count: 0,
            expected_sha256: None, category: "其他".into(), part_path: None,
            validator_value: None, validator_is_etag: false, validator_restarts: 0,
                    ..Default::default()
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
                assert!(t.error.lock().unwrap_or_else(|e| e.into_inner()).is_none());
                assert_eq!(t.path.lock().unwrap_or_else(|e| e.into_inner()).as_deref(), Some("/tmp/dl/x"));
                assert_eq!(*t.state.lock().unwrap_or_else(|e| e.into_inner()), TaskState::Done);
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
        let v = task_json(&find_task(id).unwrap());
        assert_eq!(v["allowed"], v["allowed_workers"]);
        assert_eq!(v["conn_cap"], 0);
        assert_eq!(v["cap_source"], "none");
        assert_eq!(v["http_403"], 0);
        assert_eq!(v["http_429"], 0);
        assert_eq!(v["http_503"], 0);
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
        // 终点短一截：服务器钳制/限长回的短 206 接受，剩余下一轮补
        assert_eq!(validate_range_response(100, 200, 1000, Some((100, 150, Some(1000))), Some(51)), Ok(1000));
        // 终点超过请求终点拒绝
        assert!(validate_range_response(100, 200, 1000, Some((100, 250, Some(1000))), Some(151)).is_err());
        // 总长不一致拒绝；总长 * 但已知总长可兜底；未知总长拒绝
        assert!(validate_range_response(100, 200, 1000, Some((100, 199, Some(2000))), Some(100)).is_err());
        assert_eq!(validate_range_response(100, 200, 1000, Some((100, 199, None)), Some(100)), Ok(1000));
        assert!(validate_range_response(100, 200, 0, Some((100, 199, None)), Some(100)).is_err());
        // 体长不一致拒绝；chunked 没给体长接受（按区间长收满即停）
        assert!(validate_range_response(100, 200, 1000, Some((100, 199, Some(1000))), Some(99)).is_err());
        assert_eq!(validate_range_response(100, 200, 1000, Some((100, 199, Some(1000))), None), Ok(1000));
        // 没 Content-Range
        assert!(validate_range_response(100, 200, 1000, None, Some(100)).is_err());
        // 开区间 bytes=900- 终点必须是总长-1
        assert_eq!(validate_range_response(900, u64::MAX, 1000, Some((900, 999, Some(1000))), Some(100)), Ok(1000));
        assert_eq!(validate_range_response(900, u64::MAX, 1000, Some((900, 950, Some(1000))), Some(51)), Ok(1000));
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
        assert!(!should_evict(0, 1_000_000, 4 * 1024 * 1024, 10.0, 0));        // 停滞走假死剔除
        // 假死剔除：零数据+别人还在收+满6秒才剔；全员零数据不剔
        assert!(should_evict_stalled(0, 1_000_000, 4 * 1024 * 1024, 7.0, 0));
        assert!(!should_evict_stalled(0, 0, 4 * 1024 * 1024, 30.0, 0));
        assert!(!should_evict_stalled(0, 1_000_000, 4 * 1024 * 1024, 3.0, 0));
        assert!(!should_evict_stalled(100, 1_000_000, 4 * 1024 * 1024, 30.0, 0));
        assert!(!should_evict_stalled(0, 1_000_000, 4 * 1024 * 1024, 30.0, 2));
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
        // HostNotFound 不走连接层回退、走 DNS 族回退（旧版直接判死）
        assert!(!is_conn_layer_error(&ureq::Error::HostNotFound));
        assert!(is_dns_family_error(&ureq::Error::HostNotFound, ConnFamily::Any));
        assert!(is_dns_family_error(&ureq::Error::HostNotFound, ConnFamily::V4));
        // 解析超时只在限定族时换族，Any 超时不逐族多烧两轮
        assert!(!is_dns_family_error(&ureq::Error::Timeout(ureq::Timeout::Resolve), ConnFamily::Any));
        assert!(is_dns_family_error(&ureq::Error::Timeout(ureq::Timeout::Resolve), ConnFamily::V6));
        assert!(!is_dns_family_error(&ureq::Error::Timeout(ureq::Timeout::Connect), ConnFamily::V4));
        assert!(!is_dns_family_error(&ureq::Error::StatusCode(403), ConnFamily::V4));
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
    fn friendly_dns_error() {
        let m = friendly_error_text("io: failed to lookup address information: No address associated with hostname");
        assert!(m.contains("域名解析失败"), "{m}");
        // ureq HostNotFound 的 Display 是 host not found，也要中文
        let m = friendly_error_text("host not found");
        assert!(m.contains("域名解析失败"), "{m}");
        let m = friendly_error_text("invalid proxy url");
        assert!(m.contains("代理地址格式不对") && m.contains("socks5h"), "{m}");
        // 连接类英文原文不许直达用户（2026-12-30 本地 mock 实测 parse fail 裸奔）
        let m = friendly_error_text("protocol: http parse fail: invalid HTTP version");
        assert!(m.contains("不是正常下载响应"), "{m}");
        let m = friendly_error_text("io: Connection refused (os error 111)");
        assert!(m.contains("连接被拒绝"), "{m}");
        let m = friendly_error_text("io: Connection reset by peer (os error 104)");
        assert!(m.contains("连接中途被断开"), "{m}");
    }

    #[test]
    fn tracker_relay_preserves_passkey() {
        // 带 passkey 的 http tracker 喂引擎必须走 relay，relay 地址不带 passkey
        let relay = engine_tracker_url("http://tracker.example.com/announce?passkey=SECRET1");
        assert!(relay.starts_with("http://127.0.0.1:"), "{relay}");
        assert!(relay.contains("/tracker-relay/"), "{relay}");
        assert!(!relay.contains("SECRET1"), "{relay}");
        // 同一 tracker 重复注册复用同一 id（引擎里不堆重复 announce）
        assert_eq!(relay,
            engine_tracker_url("http://tracker.example.com/announce?passkey=SECRET1"));
        // 无查询串 / UDP 原样直喂
        assert_eq!(engine_tracker_url("http://tracker.example.com/announce"),
            "http://tracker.example.com/announce");
        assert_eq!(engine_tracker_url("udp://tracker.example.com:1337/announce"),
            "udp://tracker.example.com:1337/announce");
        // 转发合并：passkey 保留，引擎参数齐全，同名键引擎赢
        let target = tracker_relay_target(
            "http://tracker.example.com/announce?passkey=SECRET1&compact=0",
            "info_hash=%01%02&peer_id=-LB0200-xxxx&port=16881&compact=1").unwrap();
        assert!(target.contains("passkey=SECRET1"), "{target}");
        assert!(target.contains("info_hash=%01%02"), "{target}");
        assert!(target.contains("compact=1") && !target.contains("compact=0"), "{target}");
        assert_eq!(tracker_failure_body("nope"), b"d14:failure reason4:nopee".to_vec());
        // 种子字节重写：announce/announce-list 换 relay，info 逐字节不变
        let info = b"d6:lengthi100e4:name4:test12:piece lengthi16384e6:pieces20:012345678901234567897:privatei1ee";
        let mut torrent = Vec::new();
        torrent.extend_from_slice(b"d8:announce42:http://tr.example/announce?passkey=SECRET2");
        torrent.extend_from_slice(b"13:announce-listll42:http://tr.example/announce?passkey=SECRET2e");
        torrent.extend_from_slice(b"l32:udp://open.example:1337/announceee");
        torrent.extend_from_slice(b"4:info");
        torrent.extend_from_slice(info);
        torrent.push(b'e');
        let rewritten = rewrite_torrent_announce(&torrent);
        let text = String::from_utf8_lossy(&rewritten);
        assert!(!text.contains("SECRET2"), "{text}");
        assert_eq!(text.matches("/tracker-relay/").count(), 2, "{text}");
        assert!(text.contains("udp://open.example:1337/announce"), "{text}");
        assert!(rewritten.windows(info.len()).any(|w| w == info), "info 必须原样");
        let meta = parse_torrent_meta(&rewritten).expect("重写后仍可解析");
        assert!(meta.private);
        // 无查询串种子原样返回；坏字节原样返回
        let plain = b"d8:announce32:udp://open.example:1337/announce4:infodee";
        assert_eq!(rewrite_torrent_announce(plain), plain.to_vec());
        assert_eq!(rewrite_torrent_announce(b"garbage"), b"garbage".to_vec());
        // 磁力 tr= 带 passkey 换 relay，其余参数不动
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=x&tr=http%3A%2F%2Ftr.example%2Fannounce%3Fpasskey%3DSECRET3";
        let rewritten = rewrite_magnet_trackers(magnet);
        assert!(!rewritten.contains("SECRET3"), "{rewritten}");
        assert!(rewritten.contains("tracker-relay"), "{rewritten}");
        assert!(rewritten.contains("dn=x"), "{rewritten}");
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
    fn proxy_url_parse_socks_and_bad_format() {
        // 空=不走代理；socks5/socks5h/带账号都认（socks-proxy feature）
        assert!(parse_proxy_url("").unwrap().is_none());
        assert!(parse_proxy_url("  ").unwrap().is_none());
        let p = parse_proxy_url("socks5://127.0.0.1:1080").unwrap().unwrap();
        assert_eq!(p.protocol(), ureq::ProxyProtocol::Socks5);
        let p = parse_proxy_url("socks5h://127.0.0.1:1080").unwrap().unwrap();
        assert_eq!(p.protocol(), ureq::ProxyProtocol::Socks5h);
        assert!(!p.resolve_target(), "socks5h 应由代理端解析域名");
        let p = parse_proxy_url("socks5h://user:pass@127.0.0.1:1080").unwrap().unwrap();
        assert_eq!(p.username(), Some("user"));
        assert_eq!(p.password(), Some("pass"));
        assert!(parse_proxy_url("http://127.0.0.1:7890").unwrap().is_some());
        // 错格式明确报错说人话，不静默直连
        for bad in ["ftp://127.0.0.1:21", "socks5://", "http://exa mple.com:7890"] {
            let e = parse_proxy_url(bad).unwrap_err();
            assert!(e.contains("代理地址格式不对") && e.contains("socks5h"), "{bad}: {e}");
        }
    }

    #[test]
    fn proxy_password_runtime_only_not_on_disk() {
        assert_eq!(
            proxy_url_without_password("socks5h://user:secret@127.0.0.1:1080"),
            "socks5h://user@127.0.0.1:1080");
        assert_eq!(
            proxy_url_without_password("http://user@127.0.0.1:7890"),
            "http://user@127.0.0.1:7890");
        assert_eq!(
            proxy_url_without_password("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890");
        let mut s = Settings::default();
        s.proxy_url = "socks5h://user:secret@127.0.0.1:1080".into();
        // 未标记：落盘原样
        assert_eq!(settings_for_disk(&s).proxy_url, s.proxy_url);
        // 标记后：落盘剥密码，内存原样保留
        s.proxy_url_runtime_only = true;
        let disk = settings_for_disk(&s);
        assert_eq!(disk.proxy_url, "socks5h://user@127.0.0.1:1080");
        assert!(!serde_json::to_string(&disk).unwrap().contains("secret"));
        assert!(s.proxy_url.contains("secret"));
    }

    #[test]
    fn auto_clean_done_days_clamped_in_normalize() {
        let mut s = Settings::default();
        s.auto_clean_done_days = u64::MAX;
        s.normalize();
        assert_eq!(s.auto_clean_done_days, 3650);
        s.auto_clean_done_days = 30;
        s.normalize();
        assert_eq!(s.auto_clean_done_days, 30);
        s.auto_clean_done_days = 0;
        s.normalize();
        assert_eq!(s.auto_clean_done_days, 0);
    }

    #[test]
    fn forbidden_persist_gate_table() {
        // 保底 8：receiving 1/2/3 且开下 <30s 不落盘，4+ 落盘
        for r in [1, 2, 3] {
            assert!(!forbidden_persist_allowed(r, 8, 0), "receiving={r}");
            assert!(!forbidden_persist_allowed(r, 8, 29), "receiving={r}");
        }
        assert!(forbidden_persist_allowed(4, 8, 0));
        assert!(forbidden_persist_allowed(8, 8, 0));
        // 已开下 >=30 秒：低 receiving 也是真限证据，落盘
        assert!(forbidden_persist_allowed(1, 8, 30));
        assert!(forbidden_persist_allowed(2, 8, 3600));
        // 保底更低时门槛同比下移
        assert!(!forbidden_persist_allowed(1, 4, 0));
        assert!(forbidden_persist_allowed(2, 4, 0));
        // cap_source 三态
        assert_eq!(cap_source_for_status(403), "http_403");
        assert_eq!(cap_source_for_status(429), "http_429");
        assert_eq!(cap_source_for_status(503), "http_503");
        assert_eq!(cap_source_for_status(200), "none");
    }

    #[test]
    fn magnet_sanitize_intercepts_crash_inputs() {
        let hex40 = "0123456789abcdef0123456789abcdef01234567";
        let btmh = format!("1220{}", "ab".repeat(32));
        // 标准 v1 / 混合保留双 hash
        assert_eq!(sanitize_magnet(&format!("magnet:?xt=urn:btih:{hex40}&dn=x")).unwrap(),
                   format!("magnet:?xt=urn:btih:{hex40}&dn=x"));
        let mixed = sanitize_magnet(&format!("magnet:?xt=urn:btih:{hex40}&xt=urn:btmh:{btmh}")).unwrap();
        assert!(mixed.contains(&format!("xt=urn:btmh:{btmh}")));
        // base32 小写接受并转大写（引擎只认大写）
        let b32 = "abcdefghijklmnopqrstuvwxyz234567";
        assert_eq!(sanitize_magnet(&format!("magnet:?xt=urn:btih:{b32}")).unwrap(),
                   format!("magnet:?xt=urn:btih:{}", b32.to_uppercase()));
        // so= 剥离：明文/编码/双重编码都不许进引擎
        for so in ["so=0-99999999", "so%3D0-99999999", "%73%6f=0-9", "%2573%256f%253d0-9"] {
            let clean = sanitize_magnet(&format!("magnet:?xt=urn:btih:{hex40}&{so}&dn=x")).unwrap();
            assert!(!clean.to_lowercase().contains("so"), "{so}: {clean}");
            assert!(clean.contains("dn=x"));
        }
        // 坏 btmh（1220+56 位 base32，引擎 panic 形态）混合时剥掉、v1 照下
        let bad_btmh = format!("1220{}", "A".repeat(56));
        let clean = sanitize_magnet(&format!("magnet:?xt=urn:btih:{hex40}&xt=urn:btmh:{bad_btmh}")).unwrap();
        assert!(!clean.contains("btmh"), "{clean}");
        // 编码绕过的坏 btmh 同样剥
        let clean = sanitize_magnet(&format!("magnet:?xt=urn:btih:{hex40}&xt=urn%3Abtmh%3A{bad_btmh}")).unwrap();
        assert!(!clean.contains("btmh"), "{clean}");
        // 纯 v2 当场中文拒；坏 btmh 单独也拒且不崩
        let e = sanitize_magnet(&format!("magnet:?xt=urn:btmh:{btmh}")).unwrap_err();
        assert!(e.contains("纯 v2"), "{e}");
        assert!(sanitize_magnet(&format!("magnet:?xt=urn:btmh:{bad_btmh}")).is_err());
        // btih 精确：截断 39/35、41 位、含非 hex、32 位含 0/1/8/9、全零都拒
        for bad in [&hex40[..39], &hex40[..35], &format!("{hex40}0"),
                    "0123456789abcdef0123456789abcdef0123456g",
                    "0123456789abcdef0123456789abcdef",
                    "0000000000000000000000000000000000000000"] {
            assert!(sanitize_magnet(&format!("magnet:?xt=urn:btih:{bad}")).is_err(), "{bad}");
            assert!(!valid_download_link(&format!("magnet:?xt=urn:btih:{bad}")), "{bad}");
        }
        // 大写 scheme/参数名/URN 规范化，dn 不丢
        let clean = sanitize_magnet(&format!("MAGNET:?XT=URN:BTIH:{}&DN=Name", hex40.to_uppercase())).unwrap();
        assert_eq!(clean, format!("magnet:?xt=urn:btih:{hex40}&dn=Name"));
        // 未知 xt 剥掉不连坐
        let clean = sanitize_magnet(&format!("magnet:?xt=urn:sha1:abc&xt=urn:btih:{hex40}")).unwrap();
        assert!(!clean.contains("sha1"));
    }

    #[test]
    fn filename_byte_budget_preserves_ext() {
        // 长中文名：<=210 字节、扩展名在、不切碎 UTF-8（String 本身合法）
        let name = sanitize_filename(&format!("{}.mp4", "影".repeat(100)));
        assert!(name.len() <= 210, "{} 字节", name.len());
        assert!(name.ends_with(".mp4"));
        assert!(name.len() > 200);
        // 长英文名
        let name = sanitize_filename(&format!("{}.zip", "a".repeat(300)));
        assert_eq!(name.len(), 210);
        assert!(name.ends_with(".zip"));
        // 无扩展名
        let name = sanitize_filename(&"影".repeat(100));
        assert!(name.len() <= 210 && name.len() > 200);
        // 多点名 tar.gz 整段保
        let name = sanitize_filename(&format!("{}.tar.gz", "备".repeat(100)));
        assert!(name.len() <= 210 && name.ends_with(".tar.gz"), "{name}");
        // 候选名 <=222：同名已存在时唯一名也守预算
        let dir = temp_dir("name-budget");
        let long = format!("{}.mp4", "影".repeat(80)); // 244 字节
        match resolve_target(&dir, &long, "https://example.com/x.mp4", None, "rename") {
            Target::Path(p) => {
                let n = p.file_name().unwrap().to_string_lossy();
                assert!(n.len() <= 222 && n.ends_with(".mp4"), "{n} {} 字节", n.len());
                std::fs::write(&p, b"x").unwrap();
                let p2 = unique_path_for(&dir, &long, "https://example.com/x.mp4", None);
                let n2 = p2.file_name().unwrap().to_string_lossy();
                assert!(n2.len() <= 222 && n2.ends_with(".mp4"), "{n2} {} 字节", n2.len());
                assert_ne!(p, p2);
            }
            Target::Skip(_) => panic!("不应 Skip"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn torrent_output_dir_priority_recorded_first() {
        let mut s = Settings::default();
        s.download_dir = "/tmp/dl".into();
        s.classify = true;
        s.follow_last_dir = true;
        s.last_save_dir = "/tmp/last".into();
        // 记录钉死目录最优先（改设置不影响老任务）
        assert_eq!(resolve_torrent_output_dir(&s, Some("/tmp/recorded"), Some("/tmp/once"), "a.mp4"),
                   "/tmp/recorded");
        // 建任务指定 > 跟随上次 > 分类
        assert_eq!(resolve_torrent_output_dir(&s, None, Some("/tmp/once"), "a.mp4"), "/tmp/once");
        assert_eq!(resolve_torrent_output_dir(&s, None, None, "a.mp4"), "/tmp/last");
        s.follow_last_dir = false;
        assert_eq!(resolve_torrent_output_dir(&s, None, None, "a.mp4"), "/tmp/dl/视频");
        // 无扩展名不硬塞分类、关分类回下载目录
        assert_eq!(resolve_torrent_output_dir(&s, None, None, "种子名"), "/tmp/dl");
        s.classify = false;
        assert_eq!(resolve_torrent_output_dir(&s, None, None, "a.mp4"), "/tmp/dl");
        // 空白记录/指定视为没有
        assert_eq!(resolve_torrent_output_dir(&s, Some("  "), Some(""), "a.mp4"), "/tmp/dl");
    }


    #[test]
    fn foundation_persistence_and_backup() {
        // 未知字段保留 + 逐字段容错
        let v: serde_json::Value = serde_json::json!({
            "max_concurrent": 7, "future_field": {"x": 1}, "speed_limit_kbps": "bad"});
        let s = settings_from_value(&v);
        assert_eq!(s.max_concurrent, 7);
        assert!(s.extra.contains_key("future_field"));
        // 坏文件隔离：复制留证、原文件不动
        let dir = std::env::temp_dir().join(format!("bd-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let bad = dir.join("x.json");
        std::fs::write(&bad, "{not json").unwrap();
        assert!(quarantine_file(&bad).is_some());
        assert!(bad.exists());
        assert!(std::fs::read_dir(&dir).unwrap().flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".bad.")));
        // 备份剥离：签名参数/代理密码不进备份
        let (stripped_url, n) = strip_url_secrets("https://h/f?token=abc&ok=1");
        assert!(!stripped_url.contains("abc") && n == 1);
        assert!(url_has_secrets("https://user:pw@h/f"));
        // 脱敏
        assert!(!redact_sensitive_text("token=abcdef123456").contains("abcdef"));
        // 未知状态降级
        let st: TaskState = serde_json::from_str("\"future_state\"").unwrap();
        assert_eq!(st, TaskState::Unknown);
        assert_eq!(st.as_str(), "paused");
        // segments 校验
        let segs = sanitize_segments(150, &[(0, 100, 200)]).unwrap();
        assert_eq!(segs[0].2, 100);
        assert!(sanitize_segments(150, &[(0, 100, 0), (50, 150, 0)]).is_none());
    }

    #[test]
    fn magnet_and_torrent_meta() {
        // base32 与 hex 同一去重键
        let hex = "0123456789abcdef0123456789abcdef01234567";
        let b32 = "AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH";
        assert_eq!(link_dedup_key(&format!("magnet:?xt=urn:btih:{hex}")),
                   link_dedup_key(&format!("magnet:?xt=urn:btih:{b32}")));
        // &amp; 还原 + 中文标点去尾 + dn 最后非空
        let m = sanitize_magnet("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&amp;dn=旧。&dn=新名字").unwrap();
        assert!(m.contains("新名字") && !m.contains("旧"));
        // 冲突 btih 报错
        assert!(sanitize_magnet("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&xt=urn:btih:ffffffffffffffffffffffffffffffffffffffff").is_err());
        // private/webseeds/file_list 解析
        let torrent = b"d8:announce11:http://tr/a4:infod5:filesld6:lengthi100e4:pathl5:a.txteed6:lengthi200e4:pathl5:b.txteee4:name4:test12:piece lengthi16384e6:pieces20:012345678901234567897:privatei1ee8:url-listl11:http://ws/fee";
        let meta = parse_torrent_meta(torrent).unwrap();
        assert!(meta.private);
        assert_eq!(meta.webseeds, vec!["http://ws/f".to_string()]);
        assert_eq!(meta.total, 300);
        assert_eq!(meta.files.len(), 2);
        // 纯 v2 无 pieces 拒绝
        let v2 = b"d4:infod12:meta versioni2e4:name4:testee";
        assert!(!parse_torrent_meta(v2).unwrap().has_pieces);
    }

    #[test]
    fn http_semantics() {
        // Retry-After 三档
        assert_eq!(retry_after_tier(30), RetryTier::Sleep);
        assert_eq!(retry_after_tier(600), RetryTier::Suspend);
        assert_eq!(retry_after_tier(7200), RetryTier::Manual);
        assert_eq!(parse_retry_after("120", 0), Some(120));
        assert!(parse_retry_after("Wed, 21 Oct 2099 07:28:00 GMT", 0).unwrap() > 3600);
        // 指数退避封顶
        assert_eq!(retry_delay_secs(2, 3), 8);
        assert_eq!(retry_delay_secs(30, 10), 60);
        // CD 解析：引号内分号、filename* 优先、加号保留
        let name = filename_from_cd(
            "attachment; filename=\"a;b+c.txt\"; filename*=UTF-8''%E4%B8%AD%E6%96%87.txt");
        assert_eq!(name.as_deref(), Some("中文.txt"));
        let name2 = filename_from_cd("attachment; filename=\"a+b.txt\"");
        assert_eq!(name2.as_deref(), Some("a+b.txt"));
        // digest：Repr-Digest / GitHub digest，不收 Content-Digest
        let hex = "a".repeat(64);
        assert_eq!(parse_repr_digest(&format!("sha-256={hex}")).unwrap(), hex);
        let mut hm = ureq::http::HeaderMap::new();
        hm.insert("content-digest", format!("sha-256=:{hex}:").parse().unwrap());
        assert!(digest_from_headers(&hm).0.is_none());
        // 登录页矩阵
        let mk = |ct: &str, name: &str, total: u64, att: bool| Probe {
            total: Some(total), range_ok: true, range_conclusive: true,
            filename: name.into(), content_type: ct.into(), status: 200,
            final_url: "https://h/x".into(), validator: None,
            attachment: att, digest_sha256: None, digest_source: String::new(), content_encoding: String::new() };
        assert!(is_login_page_probe(&mk("text/html", "f.bin", 5000, false)));
        assert!(!is_login_page_probe(&mk("text/html", "f.bin", 5000, true)));
        assert!(!is_login_page_probe(&mk("text/html", "page.html", 5000, false)));
        assert!(!is_login_page_probe(&mk("text/html", "f.bin", 20_000_000, false)));
        // 链接过期解析
        assert_eq!(link_expires_at("https://h/f?expires=1893456000"), 1893456000);
        // 空间四级
        assert_eq!(space_level(100, 1000), SpaceLevel::Blocked);
        assert_eq!(space_level(2_000_000_000, 1000), SpaceLevel::Ok);
        // 目标预订冲突键（大小写）
        assert_eq!(target_key(Path::new("/tmp/A.txt")), target_key(Path::new("/tmp/a.TXT")));
        // 夜间限速窗口跨午夜
        let mut s = Settings::default();
        s.night_speed_limit_kbps = 100; s.night_start_min = 23 * 60; s.night_end_min = 60;
        s.tz_offset_mins = 0;
        assert_eq!(night_limit_now(&s, 23 * 3600 + 1800), 100);
        assert_eq!(night_limit_now(&s, 12 * 3600), 0);
    }

    #[test]
    fn hash_gate_and_unzip_and_guard() {
        let dir = std::env::temp_dir().join(format!("bd-hash-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("f.bin");
        std::fs::write(&f, b"hello").unwrap();
        let hex = sha256_file(&f).unwrap();
        let task = make_http_task_for_test(&hex);
        assert!(hash_gate(&task, &f).unwrap());
        let bad_task = make_http_task_for_test(&"0".repeat(64));
        assert!(hash_gate(&bad_task, &f).is_err());
        // zip stored 解压 + 穿越拒绝
        let zip_path = dir.join("a.zip");
        std::fs::write(&zip_path, make_stored_zip("inner.txt", b"world")).unwrap();
        assert_eq!(auto_unzip_file(&zip_path).unwrap(), 1);
        assert_eq!(std::fs::read(dir.join("a").join("inner.txt")).unwrap(), b"world");
        let evil = dir.join("evil.zip");
        std::fs::write(&evil, make_stored_zip("../escape.txt", b"x")).unwrap();
        assert!(auto_unzip_file(&evil).is_err());
        // tar 解压
        let tar_path = dir.join("b.tar");
        std::fs::write(&tar_path, make_tar("t.txt", b"tar!")).unwrap();
        assert_eq!(auto_unzip_file(&tar_path).unwrap(), 1);
        // 守护判定
        let mut s = Settings::default();
        s.guard_metered_pause = true; s.guard_seed_on_metered = false;
        assert_eq!(guard_decide(true, 100, false, &s), GuardAction::PauseAll);
        s.guard_seed_on_metered = true;
        assert_eq!(guard_decide(true, 100, false, &s), GuardAction::PauseDownloads);
        assert_eq!(guard_decide(false, 100, false, &s), GuardAction::Allow);
        s.low_battery_stop = true; s.low_battery_percent = 20;
        assert_eq!(guard_decide(false, 10, false, &s), GuardAction::PauseDownloads);
        s.low_battery_percent = 0; // 0=关
        assert_eq!(guard_decide(false, 10, false, &s), GuardAction::Allow);
        // 计费做种真默认：下载守护关着，计费网络仍默认暂停做种
        let mut d = Settings::default();
        assert!(!d.guard_metered_pause && !d.guard_seed_on_metered);
        assert_eq!(guard_decide(true, 100, false, &d), GuardAction::PauseSeeding);
        assert_eq!(guard_decide(false, 100, false, &d), GuardAction::Allow);
        d.guard_seed_on_metered = true; // 用户显式允许计费做种
        assert_eq!(guard_decide(true, 100, false, &d), GuardAction::Allow);
        d.guard_metered_pause = true;
        assert_eq!(guard_decide(true, 100, false, &d), GuardAction::PauseDownloads);
        d.guard_seed_on_metered = false;
        assert_eq!(guard_decide(true, 100, false, &d), GuardAction::PauseAll);
        // 导入预览去重/分类
        let preview = import_preview("https://example.com/a.bin\nhttps://example.com/a.bin\nmagnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567");
        assert_eq!(preview["valid_count"].as_u64(), Some(2));
        // 标签规范化
        assert!(normalize_tags(&vec!["a".into(), "a".into()]).unwrap().len() == 1);
        assert!(normalize_tags(&(0..11).map(|i| i.to_string()).collect::<Vec<_>>()).is_err());
        // seg 聚合上限
        let task = make_http_task_for_test("");
        task.total.store(5000, Ordering::SeqCst);
        assert!(seg_aggregate(&task).len() <= 48);
        // tracker 校验
        let (ok, bad) = validate_tracker_lines("udp://t:80/a\nnot a tracker");
        assert_eq!(ok.len(), 1);
        assert_eq!(bad.len(), 1);
    }


    fn make_http_task_for_test(expected: &str) -> Arc<HttpTask> {
        let st = SavedTask { id: 999001, kind: "http".into(),
            url: "https://h/f.bin".into(), name: "f.bin".into(),
            expected_sha256: if expected.is_empty() { None } else { Some(expected.into()) },
            ..Default::default() };
        match &entry_from_saved(st, None).kind {
            TaskKind::Http(t) => t.clone(),
            _ => unreachable!(),
        }
    }
    fn make_stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let name_b = name.as_bytes();
        // local header
        out.extend_from_slice(&0x04034b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method stored
        out.extend_from_slice(&0u16.to_le_bytes()); out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // crc (not checked)
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(data);
        let cd_start = out.len();
        out.extend_from_slice(&0x02014b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra
        out.extend_from_slice(&0u16.to_le_bytes()); // comment
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // int attr
        out.extend_from_slice(&0u32.to_le_bytes()); // ext attr
        out.extend_from_slice(&0u32.to_le_bytes()); // local offset
        out.extend_from_slice(name_b);
        let cd_len = out.len() - cd_start;
        out.extend_from_slice(&0x06054b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(cd_len as u32).to_le_bytes());
        out.extend_from_slice(&(cd_start as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
    fn make_tar(name: &str, data: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 512];
        out[..name.len()].copy_from_slice(name.as_bytes());
        let size = format!("{:011o}\0", data.len());
        out[124..124 + size.len()].copy_from_slice(size.as_bytes());
        out[156] = b'0';
        out.extend_from_slice(data);
        out.resize(1024, 0);
        out.extend_from_slice(&[0u8; 1024]);
        out
    }

    #[test]
    fn evening_core_encoding_url_416_enospc() {
        assert!(host_allowed(Some("127.0.0.1:8765")));
        assert!(host_allowed(Some("localhost")));
        assert!(host_allowed(Some("[::1]:8765")));
        assert!(!host_allowed(Some("evil.example")));
        assert!(!host_allowed(None));
        // Content-Encoding 解析
        let mut hm = ureq::http::HeaderMap::new();
        assert!(content_encodings(&hm).is_empty());
        hm.insert("content-encoding", "identity".parse().unwrap());
        assert!(content_encodings(&hm).is_empty());
        hm.insert("content-encoding", "GZip".parse().unwrap());
        assert_eq!(content_encodings(&hm), vec!["gzip".to_string()]);
        assert_eq!(decodable_encoding(&content_encodings(&hm)), Some("gzip"));
        hm.insert("content-encoding", "br".parse().unwrap());
        assert_eq!(decodable_encoding(&content_encodings(&hm)), Some("br")); // B7 纯 Rust brotli
        hm.insert("content-encoding", "zstd".parse().unwrap());
        assert_eq!(decodable_encoding(&content_encodings(&hm)), None);
        hm.insert("content-encoding", "gzip, br".parse().unwrap());
        assert_eq!(content_encodings(&hm).len(), 2);
        assert_eq!(decodable_encoding(&content_encodings(&hm)), None); // 多层不解
        assert_eq!(decodable_encoding(&["deflate".to_string()]), Some("deflate"));
        assert_eq!(decodable_encoding(&["x-gzip".to_string()]), Some("gzip"));
        // multipart 判定
        assert!(is_multipart_byteranges(Some("multipart/byteranges; boundary=abc")));
        assert!(is_multipart_byteranges(Some("Multipart/ByteRanges; boundary=x")));
        assert!(!is_multipart_byteranges(Some("application/octet-stream")));
        assert!(!is_multipart_byteranges(None));
        // 保留头过滤（大小写不敏感，外部传入头不许污染编码/Range）
        let cleaned = sanitize_external_headers(&[
            ("Accept-Encoding".into(), "gzip".into()),
            ("range".into(), "bytes=0-1".into()),
            ("HOST".into(), "evil".into()),
            ("Cookie".into(), "a=b".into()),
            ("X-Bad\r\nInject".into(), "x".into()),
        ]);
        assert_eq!(cleaned, vec![("Cookie".to_string(), "a=b".to_string())]);
        // URL 规范化：中文域名 punycode、中文/空格路径编码、尾随点
        let u = normalize_http_url("https://例子.测试/文件 名.zip");
        assert!(u.starts_with("https://xn--"), "{u}");
        assert!(u.contains("%E6%96%87%E4%BB%B6%20%E5%90%8D.zip"), "{u}");
        assert_eq!(normalize_http_url("http://example.com./a.zip"), "http://example.com/a.zip");
        // 签名 query 字节不变
        let signed = "https://h/f.zip?sig=a%2Fb%7ec&expires=123";
        assert_eq!(normalize_http_url(signed), signed);
        // 磁力不动
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
        assert_eq!(normalize_http_url(magnet), magnet);
        assert!(valid_download_link("https://例子.测试/文件 名.zip"));
        assert!(valid_download_link("http://example.com/中文路径/f.zip"));
        // 去重键：%7e/%7E/~ 等价，%2F 不解开，query 只统一十六进制大小写
        assert_eq!(link_dedup_key("http://example.com/%7euser/f.zip"),
                   link_dedup_key("http://example.com/~user/f.zip"));
        assert_ne!(link_dedup_key("http://example.com/a%2Fb"),
                   link_dedup_key("http://example.com/a/b"));
        assert_eq!(link_dedup_key("http://example.com./f.zip?sig=%2f"),
                   link_dedup_key("http://example.com/f.zip?sig=%2F"));
        assert_ne!(link_dedup_key("http://example.com/f.zip?a=1&b=2"),
                   link_dedup_key("http://example.com/f.zip?b=2&a=1")); // query 不排序
        // 416 解析与三分
        assert_eq!(parse_416_total("bytes */1000"), Some(1000));
        assert_eq!(parse_416_total("bytes */0"), Some(0));
        assert_eq!(parse_416_total("bytes */*"), None);
        assert_eq!(parse_416_total("bytes 0-99/1000"), None);
        assert_eq!(classify_416(1000, Some(1000)), Range416::Complete);
        assert_eq!(classify_416(0, Some(0)), Range416::Complete); // 空文件
        assert_eq!(classify_416(1000, Some(500)), Range416::FileChanged(500));
        assert_eq!(classify_416(100, Some(1000)), Range416::Contradiction(1000));
        assert_eq!(classify_416(100, None), Range416::Unknown);
        // ENOSPC 关键词与 errno 文案对齐，不自动重试撞墙
        let enospc = std::io::Error::from_raw_os_error(28);
        let msg = errno_message(&enospc);
        assert!(msg.contains("ENOSPC"), "{msg}");
        assert!(is_permanent_error(&msg));
        assert!(is_permanent_error("磁盘空间不够了（ENOSPC），已暂停。清出空间后点继续。"));
        assert!(is_permanent_error_code("enospc"));
        assert!(is_permanent_error_code("content_encoding_unsupported"));
        assert!(is_permanent_error_code("multipart_byteranges"));
        assert!(!is_permanent_error_code("network"));
        assert!(!is_permanent_error_code(""));
    }

    #[test]
    fn evening_core_peer_scrape_checking_tiers() {
        // peer_id 自家标识：-LB0200- 前缀（0.2.x）、随机尾每次不同
        let prefix = blankdown_peer_id_prefix();
        assert_eq!(&prefix, b"-LB0200-");
        let a = librqbit::generate_peer_id(&prefix);
        let b = librqbit::generate_peer_id(&prefix);
        assert_eq!(&a.0[..8], b"-LB0200-");
        assert_ne!(a.0, b.0);
        // 日志脱敏：peer_id 随机尾遮蔽
        let redacted = redact_sensitive_text("peer -LB0200-abcdefghijkl ok");
        assert!(redacted.contains("-LB0200-[redacted]"), "{redacted}");
        assert!(!redacted.contains("abcdefghijkl"));
        // tracker 退避阶梯+封顶+抖动范围
        for (failures, lo, hi) in [(1u32, 48u64, 72u64), (2, 96, 144), (3, 192, 288),
                                    (10, 1440, 2160)] {
            let v = tracker_backoff_secs(failures, 0x1234_5678);
            assert!((lo..=hi).contains(&v), "failures={failures} v={v}");
        }
        // scrape URL 派生保留 passkey
        let hash = [0xABu8; 20];
        let u = scrape_url_for("https://tracker.example/announce?passkey=secret123", &hash).unwrap();
        assert!(u.starts_with("https://tracker.example/scrape?passkey=secret123&info_hash=%AB"), "{u}");
        assert!(scrape_url_for("https://tracker.example/announce.php", &hash)
            .unwrap().contains("/scrape.php?"));
        assert!(scrape_url_for("https://tracker.example/other", &hash).is_none());
        assert!(scrape_url_for("udp://tracker.example:6969/announce", &hash).is_none());
        // HTTP scrape bencode 样例
        let mut body = Vec::new();
        body.extend_from_slice(b"d5:filesd20:");
        body.extend_from_slice(&hash);
        body.extend_from_slice(b"d8:completei7e10:downloadedi42e10:incompletei3eeee");
        assert_eq!(parse_http_scrape(&body, &hash), Some((7, 3, 42)));
        assert_eq!(parse_http_scrape(b"d14:failure reason4:nopee", &hash), None);
        // private 闸门：private/未确认只用自带；确认公开才并全局，封顶 8
        let own = vec!["https://own/announce?passkey=x".to_string()];
        let global: Vec<String> = (0..20).map(|i| format!("udp://g{i}:6969/announce")).collect();
        assert_eq!(scrape_trackers(true, true, &own, &global), own);
        assert_eq!(scrape_trackers(false, false, &own, &global), own);
        let merged = scrape_trackers(false, true, &own, &global);
        assert_eq!(merged.len(), 8);
        assert_eq!(merged[0], own[0]);
        // 校验进度不误报已下载
        assert_eq!(torrent_progress_display(true, 400, 900), (900, 400, true));
        assert_eq!(torrent_progress_display(false, 900, 400), (900, 900, false));
        // announce-list tier 结构保留
        let meta = parse_torrent_meta(
            b"d8:announce13:http://a/annc13:announce-listll13:http://a/annc13:http://b/anncel13:http://c/anncee4:infod6:lengthi100e4:name1:f12:piece lengthi16384e6:pieces20:01234567890123456789ee").unwrap();
        assert_eq!(meta.announce_tiers.len(), 2);
        assert_eq!(meta.announce_tiers[0].len(), 2);
        assert_eq!(meta.announce_tiers[1], vec!["http://c/annc".to_string()]);
        assert_eq!(meta.announce.len(), 3);
    }

    #[test]
    fn b1_status_disposition_table() {
        // 时机问题换新连接重试，不降并发不当限流
        for st in [408, 421, 425] {
            assert_eq!(status_disposition(st), StatusDisposition::RetryNewConnection, "{st}");
            assert_eq!(classify_http_status(st), HttpErrClass::Transient);
            assert!(!is_permanent_error(&http_status_message(st)), "{st}");
        }
        // 429/503 限流退避；Retry-After 秒数与日期形都认
        assert_eq!(status_disposition(429), StatusDisposition::RateLimited);
        assert_eq!(status_disposition(503), StatusDisposition::RateLimited);
        assert_eq!(parse_retry_after("30", 1000), Some(30));
        assert!(parse_retry_after("Wed, 21 Oct 2099 07:28:00 GMT", 0).unwrap() > 3600);
        // 451 法律阻断不重试、永久类、专属 error_code，自动重试不拉起
        assert_eq!(status_disposition(451), StatusDisposition::LegalBlocked);
        assert_eq!(classify_http_status(451), HttpErrClass::Permanent);
        assert_eq!(error_code_for_status(451), "http_451");
        assert!(is_permanent_error_code("http_451"));
        assert!(is_permanent_error(&http_status_message(451)));
        assert!(http_status_message(451).contains("不会自动重试"));
        // 407 代理认证与 401 目标站登录分开
        assert_eq!(status_disposition(407), StatusDisposition::ProxyAuth);
        assert_eq!(error_code_for_status(407), "http_407");
        assert!(is_permanent_error_code("http_407"));
        assert!(http_status_message(407).contains("代理"));
        assert!(friendly_error_text("CONNECT proxy failed: 407").contains("代理"));
        // 未知码按类别：4xx 终止、5xx 有限重试
        assert_eq!(status_disposition(499), StatusDisposition::Permanent);
        assert_eq!(status_disposition(599), StatusDisposition::Transient);
        // Proxy-Authenticate 方案解析
        let mut hm = ureq::http::HeaderMap::new();
        hm.insert("proxy-authenticate", "NTLM, Basic realm=\"x\"".parse().unwrap());
        assert_eq!(proxy_auth_schemes(&hm), vec!["ntlm".to_string(), "basic".to_string()]);
    }

    #[test]
    fn b2_if_range_strong_validator_and_length_reconcile() {
        // 强 ETag 才进 If-Range；弱/列表/裸串/* 一律不用，落日期退路
        assert!(is_strong_etag("\"abc\""));
        for bad in ["W/\"abc\"", "\"a\", \"b\"", "abc", "*", "\"a\"b\""] {
            assert!(!is_strong_etag(bad), "{bad}");
            assert!(validator_from_headers(Some(bad), None).is_none(), "{bad}");
        }
        let v = validator_from_headers(Some("W/\"abc\""),
            Some("Wed, 21 Oct 2015 07:28:00 GMT")).unwrap();
        assert!(!v.is_etag, "弱 ETag 落日期退路");
        // 日期退路只认可解析 HTTP-date，垃圾串不发 If-Range
        assert!(validator_from_headers(None, Some("not-a-date")).is_none());
        assert!(validator_from_headers(None, Some("Wed, 21 Oct 2015 07:28:00 GMT")).is_some());
        // Content-Length 严格解析：重复相同认、不同拒、非数字拒、TE 并存忽略
        let mut hm = ureq::http::HeaderMap::new();
        hm.append("content-length", "100".parse().unwrap());
        hm.append("content-length", "100".parse().unwrap());
        assert_eq!(content_length_header(&hm), Ok(Some(100)));
        hm.append("content-length", "101".parse().unwrap());
        assert!(content_length_header(&hm).is_err());
        let mut hm2 = ureq::http::HeaderMap::new();
        hm2.insert("content-length", "10, 10".parse().unwrap());
        assert_eq!(content_length_header(&hm2), Ok(Some(10)));
        hm2.insert("content-length", "10x".parse().unwrap());
        assert!(content_length_header(&hm2).is_err());
        hm2.insert("transfer-encoding", "chunked".parse().unwrap());
        assert_eq!(content_length_header(&hm2), Ok(None), "TE 优先忽略 CL");
        assert_eq!(content_length_header(&ureq::http::HeaderMap::new()), Ok(None));
        // 三方对账：没字节以响应为准更新，已有字节总长变=换版
        assert_eq!(reconcile_total(0, Some(500), 0), LengthReconcile::UpdateTotal(500));
        assert_eq!(reconcile_total(1000, Some(500), 0), LengthReconcile::UpdateTotal(500));
        assert_eq!(reconcile_total(1000, Some(500), 10), LengthReconcile::FileChanged(500));
        assert_eq!(reconcile_total(1000, Some(1000), 10), LengthReconcile::Keep);
        assert_eq!(reconcile_total(1000, None, 10), LengthReconcile::Keep);
        // 实际 vs 声明
        assert_eq!(reconcile_actual(Some(100), 99), ActualLength::Short);
        assert_eq!(reconcile_actual(Some(100), 100), ActualLength::Exact);
        assert_eq!(reconcile_actual(Some(100), 101), ActualLength::Over);
        assert_eq!(reconcile_actual(None, 100), ActualLength::Unknown);
    }

    #[test]
    fn b3_slow_drip_relative_and_ewma_split() {
        assert_eq!(ewma_update(0, 1000), 1000);
        assert_eq!(ewma_update(1000, 0), 1000);
        assert_eq!(ewma_update(1000, 2000), 1300);
        // 慢滴：EWMA 不到中位 1/5、观察满 8 秒、剩余拖尾够长
        assert!(should_slow_drip(100_000, 1_000_000, 4 * 1024 * 1024, 10.0, 0));
        assert!(!should_slow_drip(250_000, 1_000_000, 4 * 1024 * 1024, 10.0, 0));
        assert!(!should_slow_drip(100_000, 1_000_000, 4 * 1024 * 1024, 5.0, 0));
        assert!(!should_slow_drip(100_000, 100_000, 4 * 1024 * 1024, 10.0, 0),
            "全员都慢（弱网/限速）不砍");
        assert!(!should_slow_drip(100_000, 1_000_000, 4 * 1024 * 1024, 10.0, 2));
        // EWMA 比例拆段：慢段留小份（钳 25%），快段留大份（钳 75%），无数据对半
        assert_eq!(ewma_split_point(0, 1000, 100, 900), 250);
        assert_eq!(ewma_split_point(0, 1000, 900, 100), 750);
        assert_eq!(ewma_split_point(0, 1000, 500, 500), 500);
        assert_eq!(ewma_split_point(100, 1100, 0, 900), 600);
        let sp = ewma_split_point(0, 1000, 300, 700);
        assert!((250..=750).contains(&sp));
    }

    #[test]
    fn b4_filename_star_rfc5987() {
        // 中文名正路 + 语言段非空 + charset 大小写
        assert_eq!(filename_from_cd(
            "attachment; filename=\"fallback.txt\"; filename*=UTF-8'zh-CN'%E4%B8%AD%E6%96%87.txt"
        ).as_deref(), Some("中文.txt"));
        assert_eq!(decode_rfc5987("utf-8''a+b%20c.txt").as_deref(), Some("a+b c.txt"),
            "+ 是字面加号");
        // ISO-8859-1 兜底
        assert_eq!(decode_rfc5987("ISO-8859-1''caf%E9.txt").as_deref(), Some("café.txt"));
        // 畸形 filename*（坏 %/坏 UTF-8/未知 charset/空）回退普通 filename
        for cd in [
            "attachment; filename=\"ok.txt\"; filename*=UTF-8''%ZZ.txt",
            "attachment; filename=\"ok.txt\"; filename*=UTF-8''%FF%FE.txt",
            "attachment; filename=\"ok.txt\"; filename*=GBK''%D6%D0.txt",
            "attachment; filename=\"ok.txt\"; filename*=UTF-8''",
        ] {
            assert_eq!(filename_from_cd(cd).as_deref(), Some("ok.txt"), "{cd}");
        }
        // 普通 filename：字面 % 不乱解，整串百分号中文才解
        assert_eq!(filename_from_cd("attachment; filename=\"100%25.txt\"").as_deref(),
            Some("100%25.txt"));
        assert_eq!(filename_from_cd(
            "attachment; filename=\"%E4%B8%AD%E6%96%87.txt\"").as_deref(), Some("中文.txt"));
        // 路径穿越净化
        let n = filename_from_cd("attachment; filename*=UTF-8''..%2F..%2Fevil.txt").unwrap();
        assert!(!n.contains('/') && !n.contains('\\'), "{n}");
        // 引号内分号与转义引号
        assert_eq!(filename_from_cd("attachment; filename=\"a;b.txt\"").as_deref(),
            Some("a;b.txt"));
    }

    #[test]
    #[test]
    fn magnet_route_classifies() {
        let h = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(magnet_route(&format!("magnet:?xt=urn:btih:{h}")), MagnetRoute::NoTrackerPublic);
        assert_eq!(magnet_route(&format!("magnet:?xt=urn:btih:{h}&tr=udp://tracker.opentrackr.org:1337/announce")), MagnetRoute::ProbeIsolated);
        assert_eq!(magnet_route(&format!("magnet:?xt=urn:btih:{h}&tr=https://pt.example.com/announce?passkey=abc")), MagnetRoute::SuspectPrivate);
        assert_eq!(magnet_route(&format!("magnet:?xt=urn:btih:{h}&tr=udp://tracker.opentrackr.org:1337/announce&tr=udp://unknown.example.org:6969/announce")), MagnetRoute::SuspectPrivate);
    }
    #[test]
    fn b5_private_gate_and_magnet_suspect() {
        // private/未确认：DHT/PEX/全局 tracker 全关；LSD 恒关（引擎无实现）
        for (priv_, known) in [(true, true), (true, false), (false, false)] {
            let g = private_gate(priv_, known);
            assert!(!g.dht && !g.pex && !g.lsd && !g.global_trackers, "{priv_} {known}");
        }
        let g = private_gate(false, true);
        assert!(g.dht && g.pex && g.global_trackers && !g.lsd);
        // 磁力 tr 带 passkey = 私有嫌疑，元数据前就按 private
        assert!(magnet_looks_private(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=http%3A%2F%2Ftr.example%2Fannounce%3Fpasskey%3DSECRET"));
        // v0.2.20：未知 tracker 主机（IP白名单型私有站无 passkey）也按嫌疑
        assert!(magnet_looks_private(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce"));
        // 已知公共 tracker / 无 tr= 纯 DHT 才按公开
        assert!(!magnet_looks_private(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce"));
        assert!(!magnet_looks_private(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"));
        // scrape 私有只问自带（回归）
        let own = vec!["https://own/announce?passkey=x".to_string()];
        let global = vec!["udp://g:6969/announce".to_string()];
        assert_eq!(scrape_trackers(true, true, &own, &global), own);
    }

    #[test]
    fn b6_bep31_retry_in_and_padding() {
        // retry in 分钟→秒、封顶 24h、never 冷却 24h、无字段 None
        assert_eq!(parse_tracker_retry_in(b"d14:failure reason2:no8:retry ini30ee"),
            Some(TrackerRetry::AfterSecs(1800)));
        assert_eq!(parse_tracker_retry_in(b"d8:retry ini100000ee"),
            Some(TrackerRetry::AfterSecs(24 * 3600)));
        assert_eq!(parse_tracker_retry_in(b"d8:retry in5:nevere"),
            Some(TrackerRetry::Never));
        assert_eq!(tracker_retry_cooldown_secs(TrackerRetry::Never), 24 * 3600);
        assert_eq!(parse_tracker_retry_in(b"d14:failure reason2:noe"), None);
        // 冷却表：记了之后剩余>0，过期归零（key 用随机 id 不含 passkey）
        let id = format!("test-{}", new_uuid());
        assert_eq!(tracker_cooldown_remaining(&id, 1000), 0);
        assert_eq!(tracker_note_retry_in(&id, b"d8:retry ini10ee", 1000), Some(600));
        assert_eq!(tracker_cooldown_remaining(&id, 1100), 500);
        assert_eq!(tracker_cooldown_remaining(&id, 2000), 0);
        // BEP47 padding：attr=p 不进 files/total，padding_bytes 单记
        let torrent = b"d4:infod5:filesld6:lengthi100e4:pathl5:a.txteed4:attr1:p6:lengthi4096e4:pathl4:.pad4:4096eed6:lengthi200e4:pathl5:b.txteee4:name4:test12:piece lengthi16384e6:pieces20:01234567890123456789ee";
        let meta = parse_torrent_meta(torrent).unwrap();
        assert_eq!(meta.files.len(), 2);
        assert_eq!(meta.total, 300);
        assert_eq!(meta.padding_bytes, 4096);
    }

    #[test]
    fn b6_bep41_url_data_and_udp_relay() {
        // URLData 编码：类型+长度+数据+EndOfOptions，超 255 分片
        assert_eq!(bep41_url_data_options("/announce?passkey=x"),
            [vec![0x2, 19], b"/announce?passkey=x".to_vec(), vec![0x0]].concat());
        let long = format!("/announce?passkey={}", "a".repeat(300));
        let opts = bep41_url_data_options(&long);
        assert_eq!(opts[0], 0x2); assert_eq!(opts[1], 255);
        assert_eq!(opts[257], 0x2);
        assert_eq!(*opts.last().unwrap(), 0x0);
        // announce 包附选项；connect 包/已带选项不附
        let mut announce = vec![0u8; 98];
        announce[8..12].copy_from_slice(&1u32.to_be_bytes());
        let with = udp_announce_with_url_data(&announce, "/announce?passkey=x");
        assert_eq!(with.len(), 98 + 2 + 19 + 1);
        assert_eq!(&with[98..100], &[0x2, 19]);
        let mut connect = vec![0u8; 16];
        connect[8..12].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(udp_announce_with_url_data(&connect, "/a?passkey=x"), connect);
        assert_eq!(udp_announce_with_url_data(&with, "/a?passkey=x"), with);
        // 无 query 的公共 UDP tracker 不走 relay、不附 URLData
        assert_eq!(engine_tracker_url("udp://tracker.example:6969/announce"),
            "udp://tracker.example:6969/announce");
        // 本地假 tracker 集成：relay 转发 announce 带 URLData passkey，
        // 响应原样回引擎侧；relay 地址本身不带 passkey
        // 沙箱环境可能禁 UDP（Operation not permitted）：绑定/发送被拒时
        // 只验编码层，relay 集成留真机；能绑就必须真跑通转发
        let Ok(fake) = std::net::UdpSocket::bind("127.0.0.1:0") else { return };
        let fake_port = fake.local_addr().unwrap().port();
        fake.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            if let Ok((n, from)) = fake.recv_from(&mut buf) {
                let _ = tx.send(buf[..n].to_vec());
                let _ = fake.send_to(b"tracker-reply", from);
            }
        });
        let relay = engine_tracker_url(
            &format!("udp://127.0.0.1:{fake_port}/announce?passkey=SECRET9"));
        assert!(relay.starts_with("udp://127.0.0.1:"), "{relay}");
        assert!(!relay.contains("SECRET9"), "relay 地址不带 passkey: {relay}");
        let relay_addr = relay.trim_start_matches("udp://").trim_end_matches("/announce");
        let Ok(client) = std::net::UdpSocket::bind("127.0.0.1:0") else { return };
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        if client.send_to(&announce, relay_addr).is_err() { return; }
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got.len(), 98 + 2 + "/announce?passkey=SECRET9".len() + 1);
        assert!(got.windows(7).any(|w| w == b"SECRET9"), "URLData 带 passkey 到 tracker");
        let mut buf = [0u8; 64];
        let (n, _) = client.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"tracker-reply");
    }

    #[test]
    fn b7_brotli_decode_and_zstd_unsupported() {
        assert_eq!(decodable_encoding(&["br".to_string()]), Some("br"));
        assert_eq!(decodable_encoding(&["zstd".to_string()]), None,
            "zstd 未引入（C 绑定风险），明确报错不写坏文件");
        assert_eq!(decodable_encoding(&["gzip".to_string(), "br".to_string()]), None);
        // 真 br 流解压（python brotli 压缩 "hello blankdown brotli" 的固定样本）
        let compressed: Vec<u8> = vec![
            0x8b, 0x0a, 0x80, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x20, 0x62,
            0x6c, 0x61, 0x6e, 0x6b, 0x64, 0x6f, 0x77, 0x6e, 0x20, 0x62,
            0x72, 0x6f, 0x74, 0x6c, 0x69, 0x03];
        let mut out = String::new();
        decode_reader(Some("br"), std::io::Cursor::new(compressed))
            .read_to_string(&mut out).unwrap();
        assert_eq!(out, "hello blankdown brotli");
        // 坏 br 流以读错误暴露，不干净收尾
        let mut sink = Vec::new();
        assert!(decode_reader(Some("br"), std::io::Cursor::new(vec![0xFF; 32]))
            .read_to_end(&mut sink).is_err());
    }

    #[test]
    fn a10_proxy_test_target_contract() {
        // 带 proxy_url（含空串）测输入框值：空串=真直连（不读环境代理）
        assert_eq!(proxy_test_target(&serde_json::json!({"proxy_url": ""}),
            "http://127.0.0.1:7890"), (String::new(), "direct"));
        assert_eq!(proxy_test_target(
            &serde_json::json!({"proxy_url": " socks5h://127.0.0.1:1080 "}),
            "http://127.0.0.1:7890"),
            ("socks5h://127.0.0.1:1080".to_string(), "input"));
        // 字段缺失/null 测已保存值
        assert_eq!(proxy_test_target(&serde_json::json!({}),
            "http://127.0.0.1:7890"),
            ("http://127.0.0.1:7890".to_string(), "manual"));
        assert_eq!(proxy_test_target(&serde_json::json!({"proxy_url": null}),
            "http://127.0.0.1:7890"),
            ("http://127.0.0.1:7890".to_string(), "manual"));
        // 坏输入一次性报错带 ms，不落盘（不改已保存设置）
        let before = current_settings().proxy_url;
        let v = proxy_test(&serde_json::json!({"proxy_url": "://bad url"}));
        assert_eq!(v["ok"], false);
        assert!(v["ms"].is_u64(), "耗时字段名 ms: {v}");
        assert_eq!(current_settings().proxy_url, before);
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
