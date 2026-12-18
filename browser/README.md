# OFDown 浏览器连接

浏览器扩展把明确选择的 HTTP(S) 地址交给本机 OFDown 桌面版，由你核对后开始下载。扩展不会转发 Cookie、登录凭证、页面正文或下载请求的自定义头。依赖登录态的链接可能无法在桌面端直接下载。

## Windows

1. 保持整个程序目录在固定位置。用 PowerShell 进入程序目录下的 `browser` 文件夹。MSI 默认位于 `$env:LOCALAPPDATA\Programs\OFDown\browser`。
2. 运行 `.\connect.ps1 -Action Preview -Browser Edge` 查看目标。确认路径后，运行 `.\connect.ps1 -Action Install -Browser Edge`。把 Edge 改为 Chrome 或 Firefox 可以选择其他浏览器。注册仅作用于当前用户。如果电脑的脚本策略限制运行，请遵守该设备的脚本签名和管理要求。
3. 按下方说明加载扩展。先启动 OFDown 桌面版，再使用浏览器发送链接。

移动或卸载程序前，在原位置执行 `.\connect.ps1 -Action Uninstall -Browser Edge`，随后从浏览器扩展管理页移除 OFDown。请为每个启用的浏览器分别注销。此命令只清理指向本目录的注册值。

## Linux 与 macOS

在桌面包的 `browser` 目录中使用 Python 3。运行 `python3 connect.py preview chrome` 检查，再运行 `python3 connect.py install chrome`。浏览器参数可改成 `edge` 或 `firefox`。取消连接使用 `python3 connect.py uninstall chrome`。安装时生成的本机清单引用绝对路径，移动目录后需要重新注册。沙盒浏览器可能无法访问外部本机组件。

## 加载扩展

| 浏览器 | 操作 |
|---|---|
| Chrome | 进入 `chrome://extensions`，打开开发者模式，选择「加载已解压的扩展程序」，选择本目录下的 `extension` 文件夹 |
| Edge | 进入 `edge://extensions`，打开开发人员模式，选择「加载解压缩的扩展」，选择 `extension` 文件夹 |
| Firefox | 进入 `about:debugging#/runtime/this-firefox`，选择「临时载入附加组件」，选择 `firefox/manifest.json`。临时加载会在浏览器重启时结束 |

## 使用与排查

- 在网页的文件链接上点右键，选「发送链接到 OFDown」。也可从扩展图标打开弹窗，手动粘贴直链。
- 「接管本页下载链接」默认关闭。开启后，在当前页面主文档中匹配普通左键点击。按住 Shift 可绕过，刷新或离开后解除。桌面端未接受时，扩展会尝试重新触发原链接一次。浏览器弹窗限制和网页脚本可能拦住这次回退，此时可按住 Shift 手动打开原链接。
- 「接管规则与连接」可修改文件后缀、是否接受 `download` 标记，以及页面和文件的排除域名。输入 `example.org` 会同时匹配其子域名。匹配预览使用表单内的规则，无需访问粘贴的 URL。保存后生效，手动右键和粘贴入口不受自动接管规则影响。
- 最小大小和 HTTP 内容类型默认关闭。启用任一项后，仅对点击的同源文件发送无凭据、无 Referer、无重定向的 HEAD，等待最多 1.8 秒。大小使用可核对的 `Content-Length`，类型使用 `Content-Type`，支持 `application/zip` 或 `video/*`。数据缺失、跨源、响应不符或连接超时时交由浏览器处理。参见 [Fetch 请求选项](https://developer.mozilla.org/en-US/docs/Web/API/RequestInit)。
- 规则页底部显示当前扩展 ID，可用「检查连接」区分宿主未注册、旧宿主或桌面当前状态。检查只查询本机连接，桌面不会弹出新建任务。同一个 Chromium 扩展加载到 Chrome 和 Edge 时共享包内 ID，注册按浏览器分别完成。
- 不会监控浏览器下载历史，也不会终止已经开始的下载。表单提交、脚本动态下载、Blob 地址和浏览器内部页面请直接使用浏览器。
- 「正在编辑任务」表示当前弹窗中已有内容，返回主窗口后重试。「无法连接本机组件」时，用 preview 核对是否注册到正确的浏览器及当前路径，确认 `ofdown-host` 可执行。自定义 `OFDOWN_HOME` 时桌面版和浏览器宿主需要使用同一目录。
- 这是可本地验证的开发者扩展，未提交扩展商店或做 Firefox 正式签名。
