# v0.2.13-beta 真机反馈（2026-12-29 20:02，用户截图）

1. 启动图标没了：桌面只剩蓝色圆圈占位图标。根源：仓库缺 mipmap/ic_launcher，CI 缺图标时生成占位图标。下一版把真正的启动图标补进仓库并去掉 CI 占位步骤。
2. 设置页重复：「系统与后台」里通知/自动打开开关与下面「后台保活」段（应用启动管理三开关、电池优化放行、通知权限按钮）内容重复，用户要求整掉重复。另：鸿蒙 7 无应用启动管理入口，该条目本应探不到就不显示，真机上仍显示「打开应用启动管理」按钮，下一版核探针并删该条目。
3. 开着魔法下不了文件：国外 10GB.bin 与国内清华镜像 ISO 都 Connection reset by peer (os error 104)，0 B、总大小探测中、自动重试。用户要求根治：开着魔法也要能下国内文件。截图 workspace/user/files/22970_7_rqjp.jpg、22972_8_0miv.jpg。
4. 大文件下载速度不够快（用户 2026-12-29 20:08 反馈，具体速度数字待问）。同时用户说「可以正常使用」（疑指关魔法后能下，待确认通知/锁屏是否正常）。
   更正（20:09 用户补充）：刚开始就直接分了 16 段，速度可以接受，不到 30 多秒下到 20%（约 40MB/s 量级）。几百 K 是起步爬坡，不是持续慢速。速度项降级为观察起步爬坡，不必大改。
5. 远程日志默认上传（用户 2026-12-29 20:11 拍板）：需要大量日志改进，必须默认上传，不要默认关。方案：Cloudflare 中转存日志、应用不塞钥匙、日志脱敏（链接保留域名与错误类型、去掉账号类信息）、设置里可关、首次启动明示。每次下载的关键事件与错误都记（探测、连接重置、重试、分段、速度、完成/失败原因）。

## 第 3 条调查与修复（2026-12-29 晚，未推送未发版）

### 根源（代码证据）
- 核心 HTTP 是 ureq 3.6 + rustls（Cargo.toml）。ureq 内部 TcpConnector 逐个试解析出的地址，但 `is_addr_specific_error` 只对 ConnectionRefused / HostUnreachable / NetworkUnreachable / NetworkDown / AddrNotAvailable 换下一个地址；**ConnectionReset 直接返回错误，永不试后面的地址**（ureq-3.6.0 src/unversioned/transport/tcp.rs）。
- 开着 VPN（TUN）时 DNS 常先给 IPv6 或 fake-ip 地址，隧道不支持该 IP 族时连接被直接 RST（sing-box/Throne 等 TUN 客户端文档均有此行为：IPv6 不通时立即 reset，靠应用自己回退 IPv4；浏览器有 Happy Eyeballs 掩盖）。我们没有回退，于是国内国外一起 reset、0 B 重试。关魔法后解析正常，所以能下。
- 排除项：代理设置为空（备份已核）、UA 智能链与 reset 无关（连接层就断了，还没轮到 UA）、探测方法不是主因（截图错误来自下载段的普通 GET，探测在后台 enrich）、HTTP/2 无关（ureq 只走 HTTP/1.1）、证书无关（reset 不是证书错误）。

### 修复（src/lib.rs，最小改动，无新开关）
- 新增 `call_with_family_fallback`：连接层错误（reset/aborted/refused/broken pipe/unreachable/UnexpectedEof）时依次换 IP 族重试 Any → IPv4Only → IPv6Only，每族独立 Agent 独立连接池（顺带避开 VPN 开关后池里死连接）；非连接层错误不重试。
- 覆盖：探测 HEAD、探测 Range 0-0、下载段 GET（含 Range/If-Range 原样重发）、.torrent 文件拉取。
- 顺手修探测短路：HEAD 给了大小但没带 Accept-Ranges 时旧版直接判单段；现存下 HEAD 结果再用 Range 0-0 核实，Range 失败回落 HEAD 结果。剪贴板 head_only 不变（不消耗一次性链接）。

### 速度（用户更正：起步几百 K 是爬坡，刚开始就分 16 段、不到 30 多秒下到 20%）
- 不大改。核过：清华镜像 HEAD 带 Accept-Ranges: bytes，探测能正确切段；智能模式初始放行 4、保底 8、上限 16，800ms 采样涨速加连接。截图 1 段是探测失败（reset）时的状态，不是分段逻辑坏。

### 自测
- Rust 单测 44/44 过（原 42 + 新增 2：连接层错误分类、本地服务第一条连接 RST 后换族重试成功拿到完整响应）。
- 真实外网：云电脑出口 probe 清华镜像 ISO 成功（status 200、total 6,655,619,072、range=true）；Hetzner 在云电脑代理环境下 CONNECT 失败，与手机环境不同，只证明代码路径通，不证明真机修好。
- 安卓目标本地 check 因缺 NDK clang 没跑成，靠 CI 构建验证。
- 真机是否修好等用户装下一版开着魔法验：国内清华镜像 + 国外文件各下一个。
6. 探测速度再快一点（用户 2026-12-29 20:12）：点下载到开始下之间的探测等待要缩短。

### 第 6 条探测提速（2026-12-29 晚，未推送未发版未改版本号）

串行等待点（读代码量出）：
- 新任务本就乐观开下（单段先下、enrich 后台探测），探测慢主要拖「切多段」和总大小显示，不是拖首字节。
- 探测串行 HEAD →（没 Accept-Ranges 时）Range 0-0，两个往返；超时连接 15 秒、等响应头至少 30 秒，慢服务器能把探测拖几十秒。
- 同一链接重复探测：剪贴板 HEAD 探完正式下载再探、恢复路径 probe 后 enrich 又 probe、跳过比大小 probe 后 enrich 又 probe。
- IP 族回退不记性：开 VPN 时每个请求都先撞 Any 重置再回退，探测两个请求撞两次、每段下载再撞。

改动（src/lib.rs，无新开关，不动 ETag/If-Range 校验与 IP 族回退本身）：
- 域名 IP 族记忆：记住每域名上次连通的族，下次优先用，撞错仍回退其余族并更新记忆。探测和下载段都受益。
- 探测结果缓存 60 秒：同链接（连请求头）重复探测直接用结果；只有 HEAD 不结论时正式探测跳过 HEAD 直接 Range。校验器最长旧 60 秒，段响应校验兜底换版。
- HEAD 竞速：HEAD 250ms 没回来就并行发 Range 0-0，先给结论者胜（HEAD 快速返回时仍先 HEAD，不消耗一次性链接；HEAD 慢过 250ms 才可能发 GET）。
- 探测超时封顶：连接最多 10 秒、等响应头最多 15 秒（设置更短按设置）。

自测数字：
- 本地可控服务 HEAD 延迟 900ms 且不给结论：竞速约 260ms 拿到 Range 结论（串行要 900ms+）。
- 本地缓存测试：首次 HEAD+Range 两请求，60 秒内再探 0 请求、<100ms（实际微秒级）。
- 外网清华镜像 probe（云电脑出口，代理慢）：首次 7.09 秒成功（total 6,655,619,072、range=true），缓存后两次 6.4µs / 1.6µs。云电脑与真机网络不同，首次耗时不代表手机。
- Rust 单测 47/47 过（原 44 + 新增 3：族顺序、竞速、缓存），外网计时测试默认忽略手动跑。
7. 全代码功能优化审查（用户 2026-12-29 20:17）：全部代码检查一遍找优化点，只看功能不看 UI。含分段慢段再拆、连接复用、起步段数、写盘合并、探测再压等候选，按证据取舍。

### 第 7 条全代码功能优化审查（2026-12-29 晚，未推送未发版未改版本号，只看功能不看 UI）

#### Rust 核心（src/lib.rs 7130→7274 行）已改
1. 备用 worker 真 bug：调度派 allowed+1 个 worker（含偷段/救援备用位），但 http_worker 回收条件 index>=allowed，备用位一进场就退出、调度每 150ms 反复重生——慢段救援/尾部抢占一直没有备用连接。改 index>allowed，抽 smart_worker_should_exit（lib.rs:2330）+单测。真测峰值连接 9=保底 8+备用 1。
2. 连接池放宽：ureq 默认每主机空闲 3 条/总 10 条/15 秒过期，16 段成波时重走 TCP+TLS 握手；改每主机 32/总 64/60 秒（lib.rs:1717-1719），Agent 缓存命中不白建 TLS 配置。
3. 空闲每 3 秒 fsync 写盘：后台 tick 无条件写任务文件+fsync+整份复制 .bak，空闲也写。改内容没变不写（lib.rs:1436）、sidecar 同样（lib.rs:2413）、.bak 改名代替整份复制（lib.rs:1152）。
4. 收尾白等 saver：sidecar saver 睡满 2 秒，join 平均白等 1 秒；改 100ms 切片（lib.rs:2846）。
5. 起步放行：smart 旧版先放 4 等 800ms 采样托回保底 8，改直接按保底起步（initial_allowed_workers lib.rs:2323）；调度轮询 150→50ms、认领轮询 200→100ms。
6. 逐块记账节流到 100ms（lib.rs:3983），防重复计数锁不节流。
7. 重试加 0–400ms 按段错开抖动；429/503 尊重 Retry-After 封顶 60 秒（retry_jitter_ms/retry_after_secs lib.rs:3534/3543）。
8. 429 风暴：note_host_conn_cap 上限没变不再整份设置 fsync（lib.rs:459）。
9. 锁粒度：snapshot_saved_tasks 与 /api/tasks 先克隆 Arc 再组装；task_json_with 设置只克隆一次（lib.rs:5469）。

已做好不用改：慢段救援（<中位数40%且拖尾>10s对半拆）、慢连接剔除、尾部抢占（最后2%重复段）、空闲偷最大剩余段、起步段数按大小、智能涨连接采样、64KB读缓冲+预取通道、pwrite 无逐块 fsync、限速虚拟时间片、各缓存有界、停滞判定与重试上限。
没改及原因：fallocate 预分配（要引 libc、收益不确定）、完成 fsync part（大文件完成多等刷盘、窗口太小）、SeqCst 弱序/零拷贝/claim 扫描（开销可忽略）、采样 800ms 改短（更抖）。

自测：cargo test 49 passed/0 failed/1 ignored（新增 2）；核心真测本地 Range/ETag 服务：12MB 多段 1.3 秒哈希一致峰值连接 9、暂停续传哈希一致、同大小换版检出整份重下最终=新版哈希、20 任务压力 20/20 哈希一致 3.0 秒。安卓 .so 与真机未测，靠 CI+下一版真机。

#### 安卓 Kotlin 侧已改（不动设置页重复段/图标/UI 视觉）
1. 每秒写盘三件套：NotifyStateStore.checkTransitions 加状态签名缓存没变跳过（DownloadService.kt:573-671）；GuardStore.write 内容没变不写；ScheduleAlarm 缓存没变跳过重设闹钟（AlarmReceiver.kt:71-125）。
2. 闹钟误取消 bug：onReceive 不带核心时间直接 scheduleNext 会取消核心定时闹钟；改后台拉核心 scheduled_at 对齐，核心没响应设 5 分钟重试不取消（AlarmReceiver.kt:18-35）。
3. 完成通知 Toast 线程 bug：轮询线程无 Looper 调 Toast 抛异常且在去重落盘前，后台下完每秒重试、自动打开轮不到；改 toastOnMain（DownloadService.kt:770-835）。
4. 备份三坑全修：导出 openOutputStream null 如实报失败+报字节数（SettingsUi.kt:1621-1648）；已完成任务备份记文件路径、恢复时文件还在跳过计数、没了才重加、旧备份 done 跳过（GuardLogic.kt:80 shouldRestoreBackupTask+单测）；三开关 threads_auto/auto_open_on_complete/auto_install_apk 补进备份、旧备份缺字段保留当前值；恢复先存设置再加任务、导入上限 10MB+IO 线程解析、按 URL 去重。
5. 服务轮询降频：设置每 3 轮拉一次、常驻通知内容没变不重复 notify、ensureChannels 缓存、无活跃轮询 1s→2s、keepAlive 改看 active 本身、电量一次读（DownloadService.kt:207-354 等）。
6. CoreApi：端口文件缓存 10 秒+GET 快速失败失效重试跟随新端口（POST 不重试防重复添加）、连接复用去 disconnect、fetchTasks(light=true) 跳过 Segment 组装、正则/分类表只建一次（CoreApi.kt:25-46,246-307,441）。
7. SecretVault 密钥与已解密密码缓存，不再每秒开 Keystore 解密（SecretVault.kt:145-153）。
8. 服务线程代次竞态守卫+stopSelf(startId)；唤醒/WiFi 锁对象复用（DownloadService.kt:49,83-91,134,346）。
9. 设置保存 Mutex 串行化防旧保存覆盖新设置（MainActivity.kt:758,779）。
10. 零碎缓存：忽略名单/扩展名解析缓存、.torrent 不再预分配 16MB、SHA-1 切片不拷贝、speedHistory 封顶清已删、logLine 加锁串行等。

没改及原因：界面轮询 350ms/剪贴板 300ms 保持即时感（单次成本已降）；设置页双 2 秒自检 tick 属重复段那批、只报告建议合并；UiPrefs 全字段写属 UI 批；任务 JSON 根治要核心轻量接口；token 等待只在首次安装；nativeStart 主线程无慢证据不挪。
已做好：唤醒锁只活跃持有+释放路径齐、剪贴板指纹防重复、刷新防重叠、设置去抖、401 重试、闹钟权限回退、完成去重+待补跳。

自测：Gradle 离线 compileReleaseKotlin+compileDebugUnitTestKotlin BUILD SUCCESSFUL；手动 JUnitCore 33 tests OK（含新增备份恢复判定 2 条）。未构建 APK、未真机验证，通知/锁屏/闹钟/备份恢复等下一版装机验。

### 第 1/2/5 条全修（2026-12-29 晚，未推送未发版未改版本号）

**1. 启动图标**
- 真图标本地一直齐全（assets/icon-512.png + mipmap 五密度 ic_launcher/ic_launcher_round，12-26 生成），问题是推送快照漏了二进制、仓库里没有，CI 才生成蓝色占位。**发版推送必须带上这些二进制文件**（mipmap-*/ic_launcher*.png 共 15 个 + 新增 foreground 5 个）。
- 新增 adaptive icon：mipmap-anydpi-v26/ic_launcher.xml + ic_launcher_round.xml（前景 ic_launcher_foreground 五密度、背景色 #2B7FEF），manifest roundIcon 改指 ic_launcher_round。
- CI 占位步骤位置：.github/workflows/build.yml 第 63-81 行「Generate launcher icon if missing」。去掉方法：图标进仓库后整段删除该 step（workflow 推送需浏览器以用户身份，主对话发版时做；留着也无害——图标存在时它不生成，但建议删掉防以后又漏推二进制时静默占位）。

**2. 设置页重复**
- 删 SystemPage 底部「后台保活」整段 + KeepAlivePage 函数 + keepalive 路由 + harmonyCaps/openHuaweiStartupManager（应用启动管理条目随段删除，鸿蒙 7 无入口）。上面一份保留：电池优化状态+按钮、通知权限、自检行、通知/自动打开开关。双 2 秒 tick 合并为一个（SettingsUi.kt 只剩一处 delay(2000)）。
- 远程日志开关并入「系统与后台」（震动开关后）。

**5. 远程日志默认上传**
- 新增 RemoteLog.kt：任务状态跃迁事件（探测/下载/暂停/完成/失败，含域名、总大小、分段数、活跃连接、速度、用时、失败原因、notice）+ logLine 运行日志同步入队；每条带 app 版本、安卓版本/SDK、品牌。脱敏：链接只留域名（账号/路径/参数全去掉，单测抓到 user:pass@ 提取 bug 已修）、磁力只记 magnet、文件名不上传、错误文本链接抹成域名。
- 默认开（UiPrefs.remoteLogEnabled 默认 true），设置可关（关掉立刻停记停传）；首次启动弹窗明示记什么/不记什么/哪关。
- 本地队列 remote-log-queue.jsonl 封顶 512KB 滚动丢旧；上传批量 50 条、最小间隔 60 秒、失败退避 5 分钟、2xx 才删队列（断网补传）。应用不塞可读日志钥匙，端点只收不发。
- **通道阻塞**：用户无 Cloudflare 账号（记忆核过，只有 Modrinth 卡 Cloudflare 人机验证的记录），连接器无 Cloudflare。RemoteLog.ENDPOINT 为空占位：现在只入队不上传。需要用户一步：注册 Cloudflare 免费账号（或主对话代注册走安全卡片），建 Worker+R2/KV 收日志后把地址填进 ENDPOINT 即开始补传，客户端不用再改。不要声称已通。

**全矩阵自测（用户要求各种情况都测，测出问题直接修）**
- Rust 单测 49 passed/1 ignored；Kotlin 单测 35/35（新增 RemoteLogLogicTest 2 条；gradle testDebugUnitTest 执行器进程被本机网络策略拦，用最小 JUnit 替身手动跑同一批编译产物）；compileReleaseKotlin+compileDebugUnitTestKotlin+assembleRelease BUILD SUCCESSFUL，APK 5,690,889 字节，aapt 确认 adaptive icon（res/BW.xml）全密度在包内，versionCode 17/0.2.13 未改。
- 核心真测矩阵 16/16（本地可控服务+真核心二进制）：空链接/坏链接拒绝、404 报错不假完成、小文件、大文件 32MB 多段（44 段）、无 Range 单段、连接重置 3 次后重试成功、429+Retry-After 后成功、暂停/续传、换版（同大小换 ETag）整份重下拿新版哈希、目录不可写报错不崩、备份导出/导入、剪贴板接口、20 任务压力全完成。哈希逐个核对。
- 测出并已修：RemoteLogLogic.hostOf 带账号链接提取成用户名（脱敏失效）→ 正则修 userinfo 并回归单测。暂停项首测失败是脚本问题（Range 绕过慢速路径），加限速后真测通过，非产品 bug。
- 未测：真机通知/锁屏/图标桌面显示/首次弹窗、远程日志真上传（端点未开通）、种子公网。等 v0.2.14 真机验。
