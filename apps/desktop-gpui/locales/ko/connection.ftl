## Connection form

connection-new = 새 연결
connection-host = 호스트
connection-port = 포트
connection-username = 사용자 이름
connection-password = 암호
connection-use-private-key = 공개 키 인증 사용
connection-private-key = 개인 키 파일
connection-choose-private-key = 파일 선택
connection-passphrase = 암호 문구(선택 사항)
connection-enter-private-key = 개인 키 파일을 선택하거나 경로를 입력하세요.
connection-private-key-encoding = 경로가 UTF-8인 개인 키 파일을 선택하세요.
connection-key-picker-error = 개인 키 파일을 선택할 수 없습니다: { $error }
connection-fingerprint = SHA256 지문
connection-host-placeholder = 호스트 이름 또는 IP 주소
connection-fingerprint-placeholder = SHA256:… (선택 사항)
connection-connect = 연결
connection-connecting = 연결 중…
connection-preparing = 준비 중…
connection-cancel = 취소
connection-invalid-host = 유효한 호스트 이름이나 IP 주소를 입력하세요.
connection-invalid-port = 포트는 1에서 65535 사이의 숫자여야 합니다.
connection-enter-username = 사용자 이름을 입력하세요.
connection-enter-password = 암호를 입력하세요.
connection-no-trust-store = 홈 디렉터리를 찾을 수 없습니다. 서버의 SHA-256 지문을 입력하세요.

## Host key verification

connection-verify-host = 이 서버의 호스트 키 확인
connection-server-address = 호스트: { $host }   포트: { $port }
connection-key-algorithm = 알고리즘: { $algorithm }
connection-verify-hint = 서버 관리자에게 지문을 확인하세요. ‘수락하고 저장’을 선택하면 ~/.ssh/known_hosts에 키를 추가합니다.
connection-known-hosts-hint = 비워 두면 ~/.ssh/known_hosts로 검증합니다. 새 호스트 키는 확인 요청이 표시됩니다.
connection-reject = 거부
connection-accept-once = 한 번만 수락
connection-accept-save = 수락하고 저장

## Saved connections and credentials

connection-saved-profile = 저장된 연결
connection-profile-title = { $name } · { $address }
connection-display-name = 표시 이름
connection-name-placeholder = 기본값: user@host:port
connection-save = 연결 저장
connection-remember-password = 암호 기억
connection-save-hint = ‘연결’을 누르면 접속 전에 프로필을 저장합니다. 기억하도록 선택한 암호는 macOS 키체인에 저장됩니다.
connection-save-hint-windows = ‘연결’을 누르면 접속 전에 프로필을 저장합니다. 기억하도록 선택한 암호는 Windows 자격 증명 관리자에 저장됩니다.
connection-save-key-hint = ‘연결’을 누르면 접속 전에 프로필과 개인 키 경로를 저장합니다. 암호 문구는 이번 연결에만 사용합니다.
connection-saved-password-hint = 정보가 일치하면 저장된 암호 사용
connection-storage-unavailable = 저장된 연결을 사용할 수 없습니다.
connection-password-retry = 저장된 암호를 사용할 수 없습니다. { $error } 암호를 입력하고 다시 시도하세요.
connection-password-missing = 저장된 암호를 사용할 수 없습니다. 암호를 입력하세요.
connection-no-home = 홈 디렉터리를 찾을 수 없습니다.
connection-read-error = 저장된 연결을 읽을 수 없습니다: { $error }
connection-invalid-json = connections.json의 { $line }행 { $column }열이 잘못되었습니다.
connection-profile-changed = 저장된 연결이 변경되었습니다. 연결 창을 다시 여세요.
connection-enter-saved-password = 이 연결에 저장할 암호를 입력하세요.
connection-keychain-rollback = { $error }. 저장된 암호를 복원하는 데도 실패했습니다: { $rollback }
connection-lock-error = 저장된 연결을 잠글 수 없습니다: { $error }
connection-expected-directory = ~/.ITerm은 디렉터리여야 합니다
connection-save-error = connections.json을 저장할 수 없습니다: { $error }
connection-invalid-keychain-password = 저장된 암호가 올바른 UTF-8이 아닙니다.
connection-read-keychain = 저장된 암호를 읽을 수 없습니다: { $error }
connection-write-keychain = 저장된 암호를 업데이트할 수 없습니다: { $error }
connection-no-keychain = 이 플랫폼에서는 암호를 저장할 수 없습니다.
connection-windows-password-too-long = Windows 자격 증명 관리자에 저장할 수 있는 암호는 UTF-8 기준 최대 2,560바이트입니다. 이번에만 사용하려면 ‘연결 저장’을 해제하세요.

## Session errors

error-connection = 연결에 실패했습니다.
error-timeout = 연결 시간이 초과되었습니다.
error-authentication = 인증에 실패했습니다. 자격 증명을 확인하세요.
error-host-key = 호스트 키 검증에 실패했습니다.
error-host-key-help = 서버 관리자에게 지문을 확인하세요.
session-window-closed = 창이 닫혔습니다.
session-lifecycle-overflow = 터미널 이벤트 대기열이 가득 차서 세션을 종료했습니다.
session-input-full = 입력 대기열이 가득 찼습니다. 입력을 다시 보내세요.
session-input-too-large = 입력 크기가 1 MiB를 초과합니다. 나누어 보내세요.

## Saved connection picker

picker-title = 저장된 연결
picker-search = 이름, 호스트 또는 사용자 이름으로 검색
picker-no-matches = 일치하는 연결이 없습니다.
picker-loading = 저장된 연결 불러오는 중…
picker-reload = 연결 다시 불러오기
