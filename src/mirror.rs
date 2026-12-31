//! 自动镜像纯逻辑（BlankDown v0.2.21 新增）。
//!
//! 本模块只做字符串层面的判断与改写，不发任何网络请求：
//! - [`MirrorRule`]：一条镜像规则，文本格式 `名称|匹配前缀或主机|模板`；
//! - [`preset_rules`]：预置常用镜像（GitHub 前缀型 + HuggingFace 主机替换型）；
//! - [`candidates`]：给一个原始链接算出「镜像候选在前、原链接垫底」的候选列表；
//! - [`MirrorBreaker`]：按主机记连续失败次数的熔断器，坏镜像自动冷却；
//! - [`choose_hash_tier`]：哈希校验来源分级（手填 > GitHub digest > 原站校验文件 > 无）。
//!
//! 设计底线：镜像只是加速尝试，原链接永远保留在候选末尾兜底；
//! 镜像结果只生成一次、绝不链式重写；非 http/https 链接不镜像。

use std::collections::{HashMap, HashSet};

/// 候选列表上限（含原链接），避免坏镜像太多时逐个试太久。
pub const MAX_CANDIDATES: usize = 6;
/// 同一主机连续失败达到这个次数就熔断。
pub const BREAKER_THRESHOLD: u32 = 3;
/// 熔断冷却秒数。
pub const BREAKER_COOLDOWN_SECS: u64 = 600;

// ---------------------------------------------------------------------------
// 镜像规则
// ---------------------------------------------------------------------------

/// 一条镜像规则。
///
/// 文本格式（每行一条）：`名称|匹配前缀或主机|模板`
///
/// - 名称：随便起，同名自定义规则会覆盖同名预置规则（改预置就靠这个）。
/// - 匹配：三种写法，大小写不敏感——
///   - 主机名，如 `huggingface.co`：只匹配该主机（不含子域名）；
///   - `*.example.com`：匹配该域名下的任意子域名；
///   - 带 `://` 的前缀，如 `https://github.com/`：匹配以此开头的链接；
///     前缀里可带 `*` 通配，如 `https://github.com/*/releases/download/*`。
/// - 模板：生成镜像链接，支持占位符——
///   - `{url}` 原始完整链接；`{scheme}` 协议（http/https）；
///   - `{host}` 原始主机名（小写、不含端口）；`{path}` 路径（含开头的 `/`，
///     以及后面的 `?查询`、`#片段`，没有路径时为空串）。
///   模板必须以 `http://`、`https://` 或 `{scheme}://` 开头，且至少含一个占位符。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorRule {
    /// 规则名（同名自定义覆盖同名预置）。
    pub name: String,
    /// 匹配条件：主机名、`*.域名`、链接前缀或带 `*` 的通配模式。
    pub matcher: String,
    /// 镜像链接模板，支持 `{url}` `{path}` `{host}` `{scheme}`。
    pub template: String,
}

impl MirrorRule {
    /// 解析一行规则文本。注释行（`#` 开头）、空行、坏行都返回 `None`，绝不崩。
    pub fn parse_line(line: &str) -> Option<MirrorRule> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        // 只切前两个 '|'，模板里万一有 '|' 也保留。
        let mut parts = line.splitn(3, '|');
        let name = parts.next()?.trim();
        let matcher = parts.next()?.trim();
        let template = parts.next()?.trim();
        if name.is_empty() || matcher.is_empty() || template.is_empty() {
            return None;
        }
        // 模板必须能生成 http/https 链接，且至少带一个占位符，
        // 否则就是写错了，跳过而不是生成一个常量假链接。
        let template_ok = template.starts_with("http://")
            || template.starts_with("https://")
            || template.starts_with("{scheme}://");
        let has_placeholder = ["{url}", "{path}", "{host}", "{scheme}"]
            .iter()
            .any(|p| template.contains(p));
        if !template_ok || !has_placeholder {
            return None;
        }
        Some(MirrorRule {
            name: name.to_string(),
            matcher: matcher.to_string(),
            template: template.to_string(),
        })
    }

    /// 这条规则是否命中给定链接（链接须是 http/https，否则恒为假）。
    pub fn matches(&self, url: &str) -> bool {
        let Some(parsed) = parse_http_url(url) else {
            return false;
        };
        let matcher = self.matcher.trim().to_ascii_lowercase();
        if let Some(suffix) = matcher.strip_prefix("*.") {
            // 子域名匹配：a.example.com 命中 *.example.com，example.com 本身不命中。
            // 必须排在通配分支前面，否则 *.example.com 会被当成链接 glob。
            parsed
                .host
                .strip_suffix(suffix)
                .map(|head| head.ends_with('.') && head.len() > 1)
                .unwrap_or(false)
        } else if matcher.contains('*') {
            // 通配模式：对完整链接做 glob 匹配（大小写不敏感）。
            glob_match(&matcher, &url.to_ascii_lowercase())
        } else if matcher.contains("://") {
            // 前缀匹配。
            url.to_ascii_lowercase().starts_with(&matcher)
        } else if let Some((host, _)) = matcher.split_once('/') {
            // 「主机/路径前缀」写法，如 github.com/owner/ 。
            parsed.host == host
                && url
                    .to_ascii_lowercase()
                    .contains(&format!("://{}", matcher))
        } else {
            // 纯主机名：精确匹配，不含子域名。
            parsed.host == matcher
        }
    }

    /// 命中时按模板生成镜像链接；不命中返回 `None`。
    pub fn apply(&self, url: &str) -> Option<String> {
        if !self.matches(url) {
            return None;
        }
        let parsed = parse_http_url(url)?;
        Some(render_template(&self.template, url, &parsed))
    }
}

/// 解析多行规则文本：`#` 注释行、空行、坏行一律跳过，好的照常收。
pub fn parse_rules(text: &str) -> Vec<MirrorRule> {
    text.lines().filter_map(MirrorRule::parse_line).collect()
}

/// 预置规则的文本形态，可直接预填到设置界面让用户改/删。
///
/// 说明：下面是公开常用的 GitHub 镜像前缀与 HuggingFace 镜像，
/// 可用性随时间变化、随时可能失效——失效时靠熔断跳过、原链接兜底；
/// 不喜欢哪条就删哪条，想换别的镜像改模板即可，格式见 [`MirrorRule`]。
pub fn preset_rules_text() -> &'static str {
    "\
# 预置镜像规则（可改可删）：名称|匹配|模板，模板支持 {url} {path} {host} {scheme}
# GitHub 发布包 / 源码包 / raw 文件走前缀型镜像（把原链接整个接在镜像域名后面）
gh-proxy|https://github.com/*/releases/download/*|https://gh-proxy.com/{url}
gh-proxy|https://github.com/*/archive/*|https://gh-proxy.com/{url}
gh-proxy|https://raw.githubusercontent.com/*|https://gh-proxy.com/{url}
gh-proxy|https://codeload.github.com/*|https://gh-proxy.com/{url}
ghproxy-mirror|https://github.com/*/releases/download/*|https://mirror.ghproxy.com/{url}
ghproxy-mirror|https://github.com/*/archive/*|https://mirror.ghproxy.com/{url}
ghproxy-mirror|https://raw.githubusercontent.com/*|https://mirror.ghproxy.com/{url}
ghproxy-mirror|https://codeload.github.com/*|https://mirror.ghproxy.com/{url}
ghproxy-net|https://github.com/*/releases/download/*|https://ghproxy.net/{url}
ghproxy-net|https://github.com/*/archive/*|https://ghproxy.net/{url}
ghproxy-net|https://raw.githubusercontent.com/*|https://ghproxy.net/{url}
ghproxy-net|https://codeload.github.com/*|https://ghproxy.net/{url}
# HuggingFace 模型/数据集文件走主机替换型镜像（只换域名、路径不变）
hf-mirror|https://huggingface.co/*/resolve/*|https://hf-mirror.com{path}
"
}

/// 预置镜像规则（解析 [`preset_rules_text`] 得到，保证文本与规则一致）。
pub fn preset_rules() -> Vec<MirrorRule> {
    parse_rules(preset_rules_text())
}

// ---------------------------------------------------------------------------
// 候选生成
// ---------------------------------------------------------------------------

/// 给原始链接算候选列表：镜像在前、原链接永远垫底。
///
/// - `enabled == false`：只回原链接（自动镜像开关关着）。
/// - 非 http/https（磁力、ftp、相对路径等）：只回原链接，不镜像。
/// - `custom_text`：用户自加的规则文本，优先级高于预置；
///   与预置同名的自定义规则会覆盖掉同名预置（改预置的办法）；
///   若文本中有一行 `#preset:off`，则完全不用预置（删光预置的办法）。
/// - 只对原链接匹配一次：镜像结果不再喂回规则，绝不链式重写。
/// - 去重（含与原链接相同的镜像结果），总数最多 [`MAX_CANDIDATES`] 个，
///   原链接始终占最后一个位置。
/// - 空链接回空列表。
pub fn candidates(url: &str, enabled: bool, custom_text: &str) -> Vec<String> {
    if url.trim().is_empty() {
        return Vec::new();
    }
    if !enabled || parse_http_url(url).is_none() {
        return vec![url.to_string()];
    }
    let custom = parse_rules(custom_text);
    let preset_off = custom_text
        .lines()
        .any(|l| l.trim().eq_ignore_ascii_case("#preset:off"));
    let custom_names: HashSet<String> = custom.iter().map(|r| r.name.clone()).collect();
    let mut rules = custom;
    if !preset_off {
        rules.extend(
            preset_rules()
                .into_iter()
                .filter(|r| !custom_names.contains(&r.name)),
        );
    }
    candidates_with_rules(url, &rules)
}

/// 用显式给定的规则列表算候选（规则顺序即候选优先级），
/// 其余规矩与 [`candidates`] 相同：只匹配原链接一次、去重、
/// 最多 [`MAX_CANDIDATES`] 个、原链接垫底。空链接回空列表。
pub fn candidates_with_rules(url: &str, rules: &[MirrorRule]) -> Vec<String> {
    if url.trim().is_empty() {
        return Vec::new();
    }
    if parse_http_url(url).is_none() {
        return vec![url.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(url.to_string()); // 与原链接相同的镜像结果直接丢弃，原链接垫底时再加
    for rule in rules {
        // 给原链接留最后一个位置，镜像最多 MAX-1 个。
        if out.len() + 1 >= MAX_CANDIDATES {
            break;
        }
        if let Some(mirrored) = rule.apply(url) {
            if seen.insert(mirrored.clone()) {
                out.push(mirrored);
            }
        }
    }
    out.push(url.to_string());
    out
}

/// 同 [`candidates`]，但把正处在熔断冷却中的镜像主机过滤掉；
/// 原链接不受熔断影响、永远保留垫底。`now` 为秒级时间戳。
pub fn candidates_avoiding_open(
    url: &str,
    enabled: bool,
    custom_text: &str,
    breaker: &MirrorBreaker,
    now: u64,
) -> Vec<String> {
    let all = candidates(url, enabled, custom_text);
    if all.len() <= 1 {
        return all;
    }
    let (mirrors, origin) = all.split_at(all.len() - 1);
    let mut out: Vec<String> = mirrors
        .iter()
        .filter(|c| match host_of(c) {
            Some(host) => !breaker.is_open(&host, now),
            None => true,
        })
        .cloned()
        .collect();
    out.extend(origin.iter().cloned());
    out
}

// ---------------------------------------------------------------------------
// 熔断器
// ---------------------------------------------------------------------------

/// 按主机记连续失败的熔断器。
///
/// 同一主机连续失败达到 [`BREAKER_THRESHOLD`] 次即熔断，
/// 冷却 [`BREAKER_COOLDOWN_SECS`] 秒内 [`MirrorBreaker::is_open`] 为真
/// （调用方应跳过该主机的镜像）；冷却过后放行重试，
/// 再次失败会重新熔断，成功一次即清零。时间由调用方注入（秒级时间戳），
/// 方便测试，也方便上层用自己的时钟。
#[derive(Debug, Default)]
pub struct MirrorBreaker {
    /// 主机（小写） -> (连续失败次数, 熔断截止时间戳)
    state: HashMap<String, (u32, u64)>,
}

impl MirrorBreaker {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记一次失败。返回记完之后该主机是否处于熔断中。
    /// 熔断期间再失败会刷新冷却截止时间。
    pub fn record_failure(&mut self, host: &str, now: u64) -> bool {
        let key = normalize_host(host);
        if key.is_empty() {
            return false;
        }
        let entry = self.state.entry(key).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(1);
        if entry.0 >= BREAKER_THRESHOLD {
            entry.1 = now.saturating_add(BREAKER_COOLDOWN_SECS);
        }
        entry.0 >= BREAKER_THRESHOLD && now < entry.1
    }

    /// 记一次成功：该主机连续失败清零、熔断解除。
    pub fn record_success(&mut self, host: &str) {
        self.state.remove(&normalize_host(host));
    }

    /// 该主机当前是否熔断（冷却中）。冷却到期即为假，放行重试。
    pub fn is_open(&self, host: &str, now: u64) -> bool {
        match self.state.get(&normalize_host(host)) {
            Some(&(count, until)) => count >= BREAKER_THRESHOLD && now < until,
            None => false,
        }
    }

    /// 该主机当前连续失败次数（没记录过为 0）。
    pub fn failure_count(&self, host: &str) -> u32 {
        self.state
            .get(&normalize_host(host))
            .map(|&(count, _)| count)
            .unwrap_or(0)
    }

    /// 清空全部记录。
    pub fn reset(&mut self) {
        self.state.clear();
    }
}

/// 当前秒级 Unix 时间戳，给上层注入 `now` 时用（取不到时回 0）。
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 哈希校验分级
// ---------------------------------------------------------------------------

/// 哈希校验值的来源等级，越靠前越可信。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashTier {
    /// 用户手填的哈希：用户亲自给的，最优先。
    UserProvided,
    /// GitHub 接口给的资产 digest（如 `sha256:...`）。
    GithubDigest,
    /// 原站同目录校验文件（如 `.sha256` / `SHA256SUMS`）里查到的。
    OriginChecksum,
    /// 没有任何哈希可用：下载完无法校验完整性。
    Unverified,
}

impl HashTier {
    /// 来源的中文名，直接给界面/日志用。
    pub fn source_name(&self) -> &'static str {
        match self {
            HashTier::UserProvided => "用户手填",
            HashTier::GithubDigest => "GitHub digest",
            HashTier::OriginChecksum => "原站校验文件",
            HashTier::Unverified => "未校验",
        }
    }

    /// 这一级是否有哈希可校验（`Unverified` 为假）。
    pub fn is_verified(&self) -> bool {
        !matches!(self, HashTier::Unverified)
    }
}

/// 按优先级挑哈希：手填 > GitHub digest > 原站校验文件 > 无。
///
/// 返回 `(哈希值, 来源名)`；都没有时回 `(None, "未校验")`。
/// 空白串视为没有；`sha256:` 前缀会被剥掉；纯十六进制值统一转小写，
/// 方便和边下边算出的哈希直接比对。需要等级枚举时用 [`choose_hash_tier_full`]。
pub fn choose_hash_tier(
    user: Option<&str>,
    github_digest: Option<&str>,
    origin_checksum: Option<&str>,
) -> (Option<String>, &'static str) {
    let (_, hash, source) = choose_hash_tier_full(user, github_digest, origin_checksum);
    (hash, source)
}

/// 同 [`choose_hash_tier`]，但连等级枚举一起返回：`(等级, 哈希值, 来源名)`。
pub fn choose_hash_tier_full(
    user: Option<&str>,
    github_digest: Option<&str>,
    origin_checksum: Option<&str>,
) -> (HashTier, Option<String>, &'static str) {
    let tiers = [
        (HashTier::UserProvided, user),
        (HashTier::GithubDigest, github_digest),
        (HashTier::OriginChecksum, origin_checksum),
    ];
    for (tier, value) in tiers {
        if let Some(hash) = normalize_hash(value) {
            return (tier, Some(hash), tier.source_name());
        }
    }
    (HashTier::Unverified, None, HashTier::Unverified.source_name())
}

/// 清洗一个哈希候选值：去空白、剥 `sha256:` 之类算法前缀、十六进制转小写。
/// 清洗后为空回 `None`。
fn normalize_hash(value: Option<&str>) -> Option<String> {
    let mut s = value?.trim();
    if s.is_empty() {
        return None;
    }
    // GitHub digest 形如 "sha256:abcdef..."，剥掉算法前缀只留哈希本体。
    if let Some((algo, rest)) = s.split_once(':') {
        let algo_lc = algo.to_ascii_lowercase();
        if matches!(
            algo_lc.as_str(),
            "sha256" | "sha1" | "sha512" | "md5" | "sha-256" | "sha-1" | "sha-512"
        ) {
            s = rest.trim();
        }
    }
    if s.is_empty() {
        return None;
    }
    if s.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(s.to_ascii_lowercase())
    } else {
        Some(s.to_string())
    }
}

// ---------------------------------------------------------------------------
// 链接拆解（纯字符串，不依赖 url 库）
// ---------------------------------------------------------------------------

/// 拆好的 http/https 链接部件。
struct ParsedUrl {
    /// 协议，小写：`http` 或 `https`。
    scheme: String,
    /// 主机名，小写、不含端口与用户信息。
    host: String,
    /// 路径（含开头 `/`）+ `?查询` + `#片段`；没有路径时为空串，
    /// 只有查询/片段时为 `/?...` 形式，保证拼到镜像域名后合法。
    path: String,
}

/// 拆解 http/https 链接；非 http/https 或拆不出主机时回 `None`。
fn parse_http_url(url: &str) -> Option<ParsedUrl> {
    let (scheme_raw, rest) = url.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    // 主机部分到第一个 / ? # 为止。
    let authority_end = rest
        .find(|c| c == '/' || c == '?' || c == '#')
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    // 去掉用户信息 user:pass@。
    let host_port = match authority.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => authority,
    };
    let host = if let Some(stripped) = host_port.strip_prefix('[') {
        // IPv6 字面量 [::1]:8080，主机取括号内。
        stripped.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    let path = if tail.is_empty() {
        String::new()
    } else if tail.starts_with('/') {
        tail.to_string()
    } else {
        format!("/{}", tail)
    };
    Some(ParsedUrl {
        scheme,
        host: host.to_ascii_lowercase(),
        path,
    })
}

/// 取链接的主机名（小写、不含端口）；非 http/https 回 `None`。
pub fn host_of(url: &str) -> Option<String> {
    parse_http_url(url).map(|p| p.host)
}

/// 是否 http/https 链接。
pub fn is_http_url(url: &str) -> bool {
    parse_http_url(url).is_some()
}

/// 把传进来的主机标识统一成小写纯主机名：
/// 容忍上层直接传完整链接或带端口的主机。
fn normalize_host(host: &str) -> String {
    let h = host.trim();
    if h.contains("://") {
        if let Some(parsed) = parse_http_url(h) {
            return parsed.host;
        }
    }
    let h = h.split('/').next().unwrap_or(h);
    let h = match h.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => h,
    };
    let h = if let Some(stripped) = h.strip_prefix('[') {
        stripped.split(']').next().unwrap_or(h)
    } else {
        h.split(':').next().unwrap_or(h)
    };
    h.trim().to_ascii_lowercase()
}

/// 单趟扫描渲染模板：替换占位符时不回头，
/// 原链接里就算含有 `{host}` 字样也不会被二次替换。
fn render_template(template: &str, url: &str, parsed: &ParsedUrl) -> String {
    let mut out = String::with_capacity(template.len() + url.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        let mut replaced = false;
        for (placeholder, value) in [
            ("{url}", url),
            ("{path}", parsed.path.as_str()),
            ("{host}", parsed.host.as_str()),
            ("{scheme}", parsed.scheme.as_str()),
        ] {
            if let Some(tail) = after.strip_prefix(placeholder) {
                out.push_str(value);
                rest = tail;
                replaced = true;
                break;
            }
        }
        if !replaced {
            // 不是认识的占位符，原样保留这个 '{' 继续扫。
            out.push('{');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

/// 带 `*` 的 glob 匹配（`*` 匹配任意长度任意字符），经典双指针回溯写法。
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = pi;
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if star_pi != usize::MAX {
            pi = star_pi + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const GH_RELEASE: &str =
        "https://github.com/6klpo/liubai-downloader/releases/download/v0.2.20-beta/liubai-downloader.apk";

    #[test]
    fn parse_rules_skips_comments_blanks_and_bad_lines() {
        let text = "\
# 这是注释
   # 缩进注释也算

好规则|example.com|https://mirror.example.com{path}
没有分隔符的一行
只有|两段
|example.com|https://mirror.example.com{path}
空模板|example.com|
没占位符|example.com|https://mirror.example.com/fixed
协议不对|example.com|ftp://mirror.example.com{path}
另一条|https://a.com/|https://b.com/{url}
";
        let rules = parse_rules(text);
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].name, "好规则");
        assert_eq!(rules[1].name, "另一条");
    }

    #[test]
    fn preset_rules_cover_github_and_huggingface() {
        let rules = preset_rules();
        assert!(rules.len() >= 10, "预置规则太少: {}", rules.len());
        // GitHub 发布包命中三个前缀镜像。
        let c = candidates(GH_RELEASE, true, "");
        assert_eq!(c.len(), 4, "三个镜像 + 原链接: {:?}", c);
        assert_eq!(c[0], format!("https://gh-proxy.com/{}", GH_RELEASE));
        assert_eq!(c[1], format!("https://mirror.ghproxy.com/{}", GH_RELEASE));
        assert_eq!(c[2], format!("https://ghproxy.net/{}", GH_RELEASE));
        assert_eq!(c[3], GH_RELEASE, "原链接永远垫底");
        // raw 与 archive 同样命中。
        let raw = "https://raw.githubusercontent.com/a/b/main/f.txt";
        assert_eq!(candidates(raw, true, "").len(), 4);
        let archive = "https://github.com/a/b/archive/refs/heads/main.zip";
        assert_eq!(candidates(archive, true, "").len(), 4);
        // HuggingFace 主机替换，路径与查询保留。
        let hf = "https://huggingface.co/org/model/resolve/main/model.bin?download=true";
        let c = candidates(hf, true, "");
        assert_eq!(
            c,
            vec![
                "https://hf-mirror.com/org/model/resolve/main/model.bin?download=true"
                    .to_string(),
                hf.to_string()
            ]
        );
        // 普通 GitHub 仓库页不是下载链接，不镜像。
        let page = "https://github.com/6klpo/liubai-downloader";
        assert_eq!(candidates(page, true, ""), vec![page.to_string()]);
    }

    #[test]
    fn disabled_or_non_http_returns_origin_only() {
        assert_eq!(
            candidates(GH_RELEASE, false, ""),
            vec![GH_RELEASE.to_string()]
        );
        for url in [
            "magnet:?xt=urn:btih:abc",
            "ftp://example.com/f.bin",
            "file:///sdcard/f.bin",
            "/relative/path.bin",
            "example.com/no-scheme.bin",
        ] {
            assert_eq!(candidates(url, true, ""), vec![url.to_string()], "{}", url);
        }
        assert!(candidates("", true, "").is_empty());
        assert!(candidates("   ", true, "").is_empty());
    }

    #[test]
    fn custom_rules_first_and_same_name_overrides_preset() {
        // 自定义排在预置前面。
        let custom = "我的镜像|github.com|https://my-mirror.example/{url}";
        let c = candidates(GH_RELEASE, true, custom);
        assert_eq!(c[0], format!("https://my-mirror.example/{}", GH_RELEASE));
        assert_eq!(c.last().unwrap(), GH_RELEASE);
        // 同名覆盖：把 gh-proxy 换成自己的，预置的 gh-proxy 不再出现。
        let custom = "gh-proxy|https://github.com/*/releases/download/*|https://mine.example/{url}";
        let c = candidates(GH_RELEASE, true, custom);
        assert!(c[0].starts_with("https://mine.example/"));
        assert!(!c.iter().any(|u| u.contains("gh-proxy.com")), "{:?}", c);
        // #preset:off 完全不用预置。
        let c = candidates(GH_RELEASE, true, "#preset:off\n");
        assert_eq!(c, vec![GH_RELEASE.to_string()]);
    }

    #[test]
    fn no_chained_rewrite() {
        // 第一条把 github 换到 mirror.example，第二条本会把 mirror.example 再换走；
        // 只匹配原链接一次，结果里绝不能出现 chained.example。
        let rules = parse_rules(
            "一跳|github.com|https://mirror.example/{url}\n\
             二跳|mirror.example|https://chained.example/{url}",
        );
        let c = candidates_with_rules(GH_RELEASE, &rules);
        assert_eq!(c.len(), 2);
        assert!(c[0].starts_with("https://mirror.example/"));
        assert!(!c.iter().any(|u| u.contains("chained.example")));
    }

    #[test]
    fn dedup_and_cap_at_six_with_origin_last() {
        // 十条规则生成十个不同镜像 + 一条重复 + 一条与原链接相同：
        // 总数封顶 6，原链接垫底，重复与原样结果被去重。
        let mut text = String::new();
        for i in 0..10 {
            text.push_str(&format!("m{}|example.com|https://m{}.example{{path}}\n", i, i));
        }
        text.push_str("重复|example.com|https://m0.example{path}\n");
        text.push_str("原样|example.com|{scheme}://{host}{path}\n");
        let rules = parse_rules(&text);
        let c = candidates_with_rules("https://example.com/a/b.bin", &rules);
        assert_eq!(c.len(), MAX_CANDIDATES);
        assert_eq!(c.last().unwrap(), "https://example.com/a/b.bin");
        let unique: HashSet<&String> = c.iter().collect();
        assert_eq!(unique.len(), c.len(), "候选里有重复: {:?}", c);
    }

    #[test]
    fn matcher_forms_host_subdomain_prefix_and_case() {
        let host_rule = MirrorRule::parse_line("r|Example.COM|https://m.example{path}").unwrap();
        assert!(host_rule.matches("https://example.com/x"));
        assert!(!host_rule.matches("https://sub.example.com/x"));
        assert!(!host_rule.matches("https://notexample.com/x"));

        let sub_rule = MirrorRule::parse_line("r|*.example.com|https://m.example{path}").unwrap();
        assert!(sub_rule.matches("https://a.example.com/x"));
        assert!(sub_rule.matches("https://a.b.example.com/x"));
        assert!(!sub_rule.matches("https://example.com/x"));

        let prefix_rule =
            MirrorRule::parse_line("r|https://example.com/dl/|https://m.example{path}").unwrap();
        assert!(prefix_rule.matches("HTTPS://EXAMPLE.COM/dl/f.bin"));
        assert!(!prefix_rule.matches("https://example.com/other/f.bin"));

        // 主机带端口、带用户信息也能正确拆。
        assert_eq!(
            host_of("https://user:pass@Example.com:8443/x").as_deref(),
            Some("example.com")
        );
        assert_eq!(host_of("magnet:?xt=urn:btih:abc"), None);
        assert!(is_http_url("http://a.com/x"));
        assert!(!is_http_url("ftp://a.com/x"));
    }

    #[test]
    fn template_placeholders_render_once() {
        let rule =
            MirrorRule::parse_line("r|example.com|{scheme}://m.example/{host}{path}").unwrap();
        assert_eq!(
            rule.apply("https://example.com/a/b.bin?x=1").as_deref(),
            Some("https://m.example/example.com/a/b.bin?x=1")
        );
        // 原链接里含 {host} 字样，渲染时不被二次替换。
        let rule = MirrorRule::parse_line("r|example.com|https://m.example/{url}").unwrap();
        assert_eq!(
            rule.apply("https://example.com/{host}").as_deref(),
            Some("https://m.example/https://example.com/{host}")
        );
        // 无路径链接 {path} 为空。
        let rule = MirrorRule::parse_line("r|example.com|https://m.example{path}").unwrap();
        assert_eq!(
            rule.apply("https://example.com").as_deref(),
            Some("https://m.example")
        );
    }

    #[test]
    fn breaker_opens_after_three_failures_and_cools_down() {
        let mut b = MirrorBreaker::new();
        assert!(!b.is_open("gh-proxy.com", 1000));
        assert!(!b.record_failure("gh-proxy.com", 1000));
        assert!(!b.record_failure("GH-Proxy.com", 1001)); // 大小写归一
        assert!(!b.is_open("gh-proxy.com", 1002));
        assert!(b.record_failure("gh-proxy.com", 1002), "第三次失败应熔断");
        assert!(b.is_open("gh-proxy.com", 1002));
        assert!(b.is_open("gh-proxy.com", 1002 + BREAKER_COOLDOWN_SECS - 1));
        assert!(
            !b.is_open("gh-proxy.com", 1002 + BREAKER_COOLDOWN_SECS),
            "冷却满 600 秒应放行"
        );
        // 冷却后重试再失败，立即重新熔断。
        let retry_at = 1002 + BREAKER_COOLDOWN_SECS;
        assert!(b.record_failure("gh-proxy.com", retry_at));
        assert!(b.is_open("gh-proxy.com", retry_at + 1));
        // 成功清零。
        b.record_success("gh-proxy.com");
        assert_eq!(b.failure_count("gh-proxy.com"), 0);
        assert!(!b.is_open("gh-proxy.com", retry_at + 1));
        // 别的主机不受影响；传完整链接也能认。
        assert!(!b.is_open("mirror.ghproxy.com", retry_at));
        b.record_failure("https://mirror.ghproxy.com/https://github.com/x", retry_at);
        assert_eq!(b.failure_count("mirror.ghproxy.com"), 1);
    }

    #[test]
    fn candidates_avoiding_open_skips_cooling_mirror_but_keeps_origin() {
        let mut b = MirrorBreaker::new();
        for _ in 0..3 {
            b.record_failure("gh-proxy.com", 5000);
        }
        let c = candidates_avoiding_open(GH_RELEASE, true, "", &b, 5001);
        assert!(!c.iter().any(|u| u.contains("gh-proxy.com")), "{:?}", c);
        assert_eq!(c.last().unwrap(), GH_RELEASE);
        assert_eq!(c.len(), 3, "剩两个镜像 + 原链接");
        // 冷却过后恢复。
        let c = candidates_avoiding_open(GH_RELEASE, true, "", &b, 5000 + 600);
        assert_eq!(c.len(), 4);
    }

    #[test]
    fn hash_tier_priority_and_normalization() {
        // 手填最优先，剥前缀、转小写。
        let (hash, source) = choose_hash_tier(
            Some(" SHA256:ABCDEF0123 "),
            Some("sha256:1111"),
            Some("2222"),
        );
        assert_eq!(hash.as_deref(), Some("abcdef0123"));
        assert_eq!(source, "用户手填");
        // 手填为空白时落到 GitHub digest。
        let (tier, hash, source) =
            choose_hash_tier_full(Some("  "), Some("sha256:AABB"), Some("ccdd"));
        assert_eq!(tier, HashTier::GithubDigest);
        assert_eq!(hash.as_deref(), Some("aabb"));
        assert_eq!(source, "GitHub digest");
        assert!(tier.is_verified());
        // 再落到原站校验文件。
        let (tier, hash, source) = choose_hash_tier_full(None, None, Some("CCDD"));
        assert_eq!(tier, HashTier::OriginChecksum);
        assert_eq!(hash.as_deref(), Some("ccdd"));
        assert_eq!(source, "原站校验文件");
        // 都没有：未校验。
        let (tier, hash, source) = choose_hash_tier_full(None, Some(""), None);
        assert_eq!(tier, HashTier::Unverified);
        assert_eq!(hash, None);
        assert_eq!(source, "未校验");
        assert!(!tier.is_verified());
    }
}
