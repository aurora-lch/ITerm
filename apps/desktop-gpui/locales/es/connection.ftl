## Connection form

connection-new = Nueva conexión
connection-host = Host
connection-port = Puerto
connection-username = Nombre de usuario
connection-password = Contraseña
connection-use-private-key = Usar clave pública
connection-private-key = Archivo de clave privada
connection-choose-private-key = Elegir archivo
connection-passphrase = Frase de contraseña (opcional)
connection-enter-private-key = Elija un archivo de clave privada o introduzca su ruta.
connection-private-key-encoding = Elija una clave privada cuya ruta esté en UTF-8.
connection-key-picker-error = No se pudo seleccionar el archivo de clave privada: { $error }
connection-fingerprint = Huella SHA256
connection-host-placeholder = Nombre del host o dirección IP
connection-fingerprint-placeholder = SHA256:… (opcional)
connection-connect = Conectar
connection-connecting = Conectando…
connection-preparing = Preparando…
connection-cancel = Cancelar
connection-invalid-host = Introduzca un nombre de host o una dirección IP válidos.
connection-invalid-port = El puerto debe ser un número entre 1 y 65535.
connection-enter-username = Introduzca un nombre de usuario.
connection-enter-password = Introduzca una contraseña.
connection-no-trust-store = No se encontró la carpeta personal. Introduzca la huella SHA-256 del servidor.

## Host key verification

connection-verify-host = Verificar la clave de host de este servidor
connection-server-address = Host: { $host }   Puerto: { $port }
connection-key-algorithm = Algoritmo: { $algorithm }
connection-verify-hint = Confirme esta huella con el administrador del servidor. «Aceptar y guardar» añade la clave a ~/.ssh/known_hosts.
connection-known-hosts-hint = Deje el campo vacío para verificar la clave con ~/.ssh/known_hosts. Se le pedirá que verifique las claves de host nuevas.
connection-reject = Rechazar
connection-accept-once = Aceptar una vez
connection-accept-save = Aceptar y guardar

## Saved connections and credentials

connection-saved-profile = Conexión guardada
connection-profile-title = { $name } · { $address }
connection-display-name = Nombre para mostrar
connection-name-placeholder = Por defecto: user@host:port
connection-save = Guardar conexión
connection-remember-password = Recordar contraseña
connection-save-hint = «Conectar» guarda el perfil antes de iniciar la conexión. Las contraseñas que se recuerdan se guardan en el llavero de macOS.
connection-save-hint-windows = «Conectar» guarda el perfil antes de iniciar la conexión. Las contraseñas que se recuerdan se guardan en el Administrador de credenciales de Windows.
connection-save-key-hint = «Conectar» guarda el perfil y la ruta de la clave privada antes de iniciar la conexión. La frase de contraseña solo se usa para esta conexión.
connection-saved-password-hint = Guardada si coinciden los datos
connection-storage-unavailable = Las conexiones guardadas no están disponibles.
connection-password-retry = No se pudo usar la contraseña guardada. { $error } Introduzca una contraseña para volver a intentarlo.
connection-password-missing = La contraseña guardada no está disponible. Introduzca una contraseña.
connection-no-home = No se encuentra su carpeta personal.
connection-read-error = No se pudieron leer las conexiones guardadas: { $error }
connection-invalid-json = Error en connections.json en la línea { $line }, columna { $column }.
connection-profile-changed = La conexión guardada ha cambiado. Vuelva a abrir el diálogo de conexión.
connection-enter-saved-password = Introduzca la contraseña que desea recordar para esta conexión.
connection-keychain-rollback = { $error }. Tampoco se pudo restaurar la contraseña guardada: { $rollback }
connection-lock-error = No se pudo bloquear el acceso a las conexiones guardadas: { $error }
connection-expected-directory = se esperaba un directorio en ~/.ITerm
connection-save-error = No se pudo guardar connections.json: { $error }
connection-invalid-keychain-password = La contraseña guardada no es UTF-8 válido.
connection-read-keychain = No se pudo leer la contraseña guardada: { $error }
connection-write-keychain = No se pudo actualizar la contraseña guardada: { $error }
connection-no-keychain = Esta plataforma no permite almacenar contraseñas.
connection-windows-password-too-long = El Administrador de credenciales de Windows admite hasta 2560 bytes UTF-8 por contraseña. Desmarque «Guardar conexión» para usar esta contraseña solo una vez.

## Session errors

error-connection = Error de conexión.
error-timeout = Se agotó el tiempo de espera de la conexión.
error-authentication = Error de autenticación. Compruebe sus credenciales.
error-host-key = No se pudo verificar la clave de host.
error-host-key-help = Confirme la huella con el administrador del servidor.
session-window-closed = Ventana cerrada.
session-lifecycle-overflow = La cola de eventos del terminal se desbordó y se cerró la sesión.
session-input-full = La cola de entrada está llena. Intente enviar de nuevo esta entrada.
session-input-too-large = La entrada supera el límite de 1 MiB. Envíela en partes más pequeñas.

## Saved connection picker

picker-title = Conexiones guardadas
picker-search = Buscar por nombre, host o usuario
picker-no-matches = No hay conexiones coincidentes.
picker-loading = Cargando conexiones guardadas…
picker-reload = Volver a cargar conexiones
