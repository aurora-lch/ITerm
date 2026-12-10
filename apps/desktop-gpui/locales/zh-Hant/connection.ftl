## Connection form

connection-new = 新增連線
connection-host = 主機
connection-port = 連接埠
connection-username = 使用者名稱
connection-password = 密碼
connection-use-private-key = 使用公開金鑰
connection-private-key = 私密金鑰檔案
connection-choose-private-key = 選擇檔案
connection-passphrase = 私密金鑰的通關密語（選填）
connection-enter-private-key = 請選擇私密金鑰檔案或輸入檔案路徑。
connection-private-key-encoding = 請選擇路徑使用 UTF-8 編碼的私密金鑰檔案。
connection-key-picker-error = 無法選擇私密金鑰檔案：{ $error }
connection-fingerprint = SHA256 指紋
connection-host-placeholder = 主機名稱或 IP 位址
connection-fingerprint-placeholder = SHA256:…（選填）
connection-connect = 連線
connection-connecting = 正在連線…
connection-preparing = 正在準備…
connection-cancel = 取消
connection-invalid-host = 請輸入有效的主機名稱或 IP 位址。
connection-invalid-port = 連接埠必須是 1 到 65535 之間的整數。
connection-enter-username = 請輸入使用者名稱。
connection-enter-password = 請輸入密碼。
connection-no-trust-store = 找不到個人目錄。請輸入伺服器的 SHA-256 指紋。

## Host key verification

connection-verify-host = 驗證此伺服器的主機金鑰
connection-server-address = 主機：{ $host }　連接埠：{ $port }
connection-key-algorithm = 演算法：{ $algorithm }
connection-verify-hint = 請與伺服器管理員核對指紋。選擇「接受並儲存」會將金鑰新增到 ~/.ssh/known_hosts。
connection-known-hosts-hint = 留空時使用 ~/.ssh/known_hosts 驗證。首次遇到的主機金鑰需要你確認。
connection-reject = 拒絕
connection-accept-once = 僅接受一次
connection-accept-save = 接受並儲存

## Saved connections and credentials

connection-saved-profile = 已儲存的連線
connection-profile-title = { $name } · { $address }
connection-display-name = 顯示名稱
connection-name-placeholder = 預設為 使用者名稱@主機:連接埠
connection-save = 儲存連線
connection-remember-password = 記住密碼
connection-save-hint = 點選「連線」會先儲存連線資訊，再連線伺服器。記住的密碼將存入 macOS 鑰匙圈。
connection-save-hint-windows = 點選「連線」會先儲存連線資訊，再連線伺服器。記住的密碼將存入 Windows 認證管理員。
connection-save-key-hint = 點選「連線」會先儲存連線資訊和私密金鑰路徑，再連線伺服器。私密金鑰的通關密語僅用於這次連線。
connection-saved-password-hint = 連線資訊相符時使用已儲存的密碼
connection-storage-unavailable = 無法使用已儲存的連線。
connection-password-retry = 無法使用已存密碼。{ $error } 請輸入密碼後重試。
connection-password-missing = 無法取得已存密碼。請輸入密碼。
connection-no-home = 找不到你的個人目錄。
connection-read-error = 無法讀取已儲存的連線：{ $error }
connection-invalid-json = connections.json 第 { $line } 行第 { $column } 欄的格式有誤。
connection-profile-changed = 已儲存的連線已更改。請重新開啟連線對話方塊。
connection-enter-saved-password = 請輸入要為此連線記住的密碼。
connection-keychain-rollback = { $error }。恢復已儲存的密碼時也發生了錯誤：{ $rollback }
connection-lock-error = 無法鎖定已儲存的連線：{ $error }
connection-expected-directory = ~/.ITerm 必須是目錄
connection-save-error = 無法儲存 connections.json：{ $error }
connection-invalid-keychain-password = 已儲存的密碼不是有效的 UTF-8 文字。
connection-read-keychain = 無法讀取已儲存的密碼：{ $error }
connection-write-keychain = 無法更新已儲存的密碼：{ $error }
connection-no-keychain = 目前平台不支援儲存密碼。
connection-windows-password-too-long = Windows 認證管理員最多可儲存 2,560 個 UTF-8 位元組的密碼。取消勾選「儲存連線」即可僅在這次連線中使用該密碼。

## Session errors

error-connection = 連線失敗。
error-timeout = 連線逾時。
error-authentication = 身分驗證失敗。請檢查登入資訊。
error-host-key = 主機金鑰驗證失敗。
error-host-key-help = 請與伺服器管理員核對指紋。
session-window-closed = 視窗已關閉。
session-lifecycle-overflow = 終端機狀態事件佇列已滿，工作階段已關閉。
session-input-full = 輸入佇列已滿，請稍後重新傳送這次輸入。
session-input-too-large = 輸入超過 1 MiB 限制，請分段傳送。

## Saved connection picker

picker-title = 已儲存的連線
picker-search = 搜尋名稱、主機或使用者名稱
picker-no-matches = 沒有找到相符的連線。
picker-loading = 正在讀取已儲存的連線…
picker-reload = 重新讀取連線
