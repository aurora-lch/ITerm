## Connection form

connection-new = 新規接続
connection-host = ホスト
connection-port = ポート
connection-username = ユーザ名
connection-password = パスワード
connection-use-private-key = 公開鍵認証を使用
connection-private-key = 秘密鍵ファイル
connection-choose-private-key = ファイルを選択
connection-passphrase = パスフレーズ（任意）
connection-enter-private-key = 秘密鍵ファイルを選択するか、パスを入力してください。
connection-private-key-encoding = パスが UTF-8 の秘密鍵ファイルを選択してください。
connection-key-picker-error = 秘密鍵ファイルを選択できませんでした：{ $error }
connection-fingerprint = SHA256 フィンガープリント
connection-host-placeholder = ホスト名または IP アドレス
connection-fingerprint-placeholder = SHA256:…（任意）
connection-connect = 接続
connection-connecting = 接続中…
connection-preparing = 準備中…
connection-cancel = キャンセル
connection-invalid-host = 有効なホスト名または IP アドレスを入力してください。
connection-invalid-port = ポートは 1 から 65535 までの数値で指定してください。
connection-enter-username = ユーザ名を入力してください。
connection-enter-password = パスワードを入力してください。
connection-no-trust-store = ホームディレクトリが見つかりません。サーバーの SHA-256 フィンガープリントを入力してください。

## Host key verification

connection-verify-host = このサーバーのホスト鍵を確認
connection-server-address = ホスト：{ $host }　ポート：{ $port }
connection-key-algorithm = アルゴリズム：{ $algorithm }
connection-verify-hint = サーバー管理者にフィンガープリントを確認してください。「受け入れて保存」を選ぶと鍵が ~/.ssh/known_hosts に追加されます。
connection-known-hosts-hint = 空欄にすると ~/.ssh/known_hosts で照合します。新しいホスト鍵の場合は確認を求められます。
connection-reject = 拒否
connection-accept-once = 今回のみ受け入れる
connection-accept-save = 受け入れて保存

## Saved connections and credentials

connection-saved-profile = 保存済みの接続
connection-profile-title = { $name } · { $address }
connection-display-name = 表示名
connection-name-placeholder = 既定：user@host:port
connection-save = 接続を保存
connection-remember-password = パスワードを記憶
connection-save-hint = 「接続」を選ぶと、接続前にプロファイルを保存します。記憶するパスワードは macOS のキーチェーンに保存されます。
connection-save-hint-windows = 「接続」を選ぶと、接続前にプロファイルを保存します。記憶するパスワードは Windows の資格情報マネージャーに保存されます。
connection-save-key-hint = 「接続」を選ぶと、接続前にプロファイルと秘密鍵のパスを保存します。パスフレーズは今回の接続にのみ使用します。
connection-saved-password-hint = 詳細が一致すれば保存済み
connection-storage-unavailable = 保存済みの接続を利用できません。
connection-password-retry = 保存済みのパスワードを使用できませんでした。{ $error } パスワードを入力してやり直してください。
connection-password-missing = 保存済みのパスワードを利用できません。パスワードを入力してください。
connection-no-home = ホームディレクトリが見つかりません。
connection-read-error = 保存済みの接続を読み込めませんでした：{ $error }
connection-invalid-json = connections.json の { $line } 行 { $column } 列にエラーがあります。
connection-profile-changed = 保存済みの接続が変更されました。接続ダイアログを開き直してください。
connection-enter-saved-password = この接続用に記憶するパスワードを入力してください。
connection-keychain-rollback = { $error }。保存済みのパスワードも復元できませんでした：{ $rollback }
connection-lock-error = 保存済みの接続をロックできませんでした：{ $error }
connection-expected-directory = ~/.ITerm はディレクトリである必要があります
connection-save-error = connections.json を保存できませんでした：{ $error }
connection-invalid-keychain-password = 保存済みのパスワードが有効な UTF-8 ではありません。
connection-read-keychain = 保存済みのパスワードを読み込めませんでした：{ $error }
connection-write-keychain = 保存済みのパスワードを更新できませんでした：{ $error }
connection-no-keychain = このプラットフォームではパスワードを保存できません。
connection-windows-password-too-long = Windows の資格情報マネージャーでは、パスワードは UTF-8 で 2,560 バイトまでです。今回だけ使用するには「接続を保存」のチェックを外してください。

## Session errors

error-connection = 接続に失敗しました。
error-timeout = 接続がタイムアウトしました。
error-authentication = 認証に失敗しました。認証情報を確認してください。
error-host-key = ホスト鍵を検証できませんでした。
error-host-key-help = サーバー管理者にフィンガープリントを確認してください。
session-window-closed = ウインドウが閉じられました。
session-lifecycle-overflow = ターミナルのイベントキューが上限に達したため、セッションを閉じました。
session-input-full = 入力キューがいっぱいです。もう一度送信してください。
session-input-too-large = 入力が上限の 1 MiB を超えています。小分けにして送信してください。

## Saved connection picker

picker-title = 保存済みの接続
picker-search = 名前、ホスト、ユーザ名で検索
picker-no-matches = 一致する接続はありません。
picker-loading = 保存済みの接続を読み込み中…
picker-reload = 接続を再読み込み
