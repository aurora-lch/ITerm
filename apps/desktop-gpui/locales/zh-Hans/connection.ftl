## Connection form

connection-new = 新建连接
connection-host = 主机
connection-port = 端口
connection-username = 用户名
connection-password = 密码
connection-use-private-key = 使用公钥
connection-private-key = 私钥文件
connection-choose-private-key = 选择文件
connection-passphrase = 私钥口令（选填）
connection-enter-private-key = 请选择私钥文件或输入文件路径。
connection-private-key-encoding = 请选择路径使用 UTF-8 编码的私钥文件。
connection-key-picker-error = 无法选择私钥文件：{ $error }
connection-fingerprint = SHA256 指纹
connection-host-placeholder = 主机名或 IP 地址
connection-fingerprint-placeholder = SHA256:…（选填）
connection-connect = 连接
connection-connecting = 正在连接…
connection-preparing = 正在准备…
connection-cancel = 取消
connection-invalid-host = 请输入有效的主机名或 IP 地址。
connection-invalid-port = 端口必须是 1 到 65535 之间的整数。
connection-enter-username = 请输入用户名。
connection-enter-password = 请输入密码。
connection-no-trust-store = 找不到主目录。请输入服务器的 SHA-256 指纹。

## Host key verification

connection-verify-host = 验证此服务器的主机密钥
connection-server-address = 主机：{ $host }　端口：{ $port }
connection-key-algorithm = 算法：{ $algorithm }
connection-verify-hint = 请与服务器管理员核对指纹。选择“接受并保存”会将密钥添加到 ~/.ssh/known_hosts。
connection-known-hosts-hint = 留空时使用 ~/.ssh/known_hosts 验证。首次遇到的主机密钥需要你确认。
connection-reject = 拒绝
connection-accept-once = 仅接受一次
connection-accept-save = 接受并保存

## Saved connections and credentials

connection-saved-profile = 已保存的连接
connection-profile-title = { $name } · { $address }
connection-display-name = 显示名称
connection-name-placeholder = 默认为 用户名@主机:端口
connection-save = 保存连接
connection-remember-password = 记住密码
connection-save-hint = 点击“连接”会先保存连接信息，再连接服务器。记住的密码将存入 macOS 钥匙串。
connection-save-hint-windows = 点击“连接”会先保存连接信息，再连接服务器。记住的密码将存入 Windows 凭据管理器。
connection-save-key-hint = 点击“连接”会先保存连接信息和私钥路径，再连接服务器。私钥口令仅用于本次连接。
connection-saved-password-hint = 连接信息匹配时使用已存密码
connection-storage-unavailable = 无法使用已保存的连接。
connection-password-retry = 无法使用已存密码。{ $error } 请输入密码后重试。
connection-password-missing = 无法获取已存密码。请输入密码。
connection-no-home = 找不到你的主目录。
connection-read-error = 无法读取已保存的连接：{ $error }
connection-invalid-json = connections.json 第 { $line } 行第 { $column } 列的格式有误。
connection-profile-changed = 已保存的连接已更改。请重新打开连接对话框。
connection-enter-saved-password = 请输入要为此连接记住的密码。
connection-keychain-rollback = { $error }。恢复已保存的密码时也发生了错误：{ $rollback }
connection-lock-error = 无法锁定已保存的连接：{ $error }
connection-expected-directory = ~/.ITerm 必须是目录
connection-save-error = 无法保存 connections.json：{ $error }
connection-invalid-keychain-password = 已保存的密码不是有效的 UTF-8 文本。
connection-read-keychain = 无法读取已保存的密码：{ $error }
connection-write-keychain = 无法更新已保存的密码：{ $error }
connection-no-keychain = 当前平台不支持保存密码。
connection-windows-password-too-long = Windows 凭据管理器最多可保存 2,560 个 UTF-8 字节的密码。取消勾选“保存连接”即可仅在本次连接中使用该密码。

## Session errors

error-connection = 连接失败。
error-timeout = 连接超时。
error-authentication = 身份验证失败。请检查登录凭据。
error-host-key = 主机密钥验证失败。
error-host-key-help = 请与服务器管理员核对指纹。
session-window-closed = 窗口已关闭。
session-lifecycle-overflow = 终端状态事件队列已满，会话已关闭。
session-input-full = 无法将输入加入队列，会话已关闭。请重新连接以继续。
session-input-too-large = 输入超过 1 MiB 限制，会话已关闭。

## Saved connection picker

picker-title = 已保存的连接
picker-search = 搜索名称、主机或用户名
picker-no-matches = 没有找到匹配的连接。
picker-loading = 正在读取已保存的连接…
picker-reload = 重新读取连接
