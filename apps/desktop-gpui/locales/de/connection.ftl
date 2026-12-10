## Connection form

connection-new = Neue Verbindung
connection-host = Host
connection-port = Port
connection-username = Benutzername
connection-password = Passwort
connection-use-private-key = Öffentlichen Schlüssel verwenden
connection-private-key = Private Schlüsseldatei
connection-choose-private-key = Datei auswählen
connection-passphrase = Passphrase (optional)
connection-enter-private-key = Wählen Sie eine private Schlüsseldatei aus oder geben Sie ihren Pfad ein.
connection-private-key-encoding = Wählen Sie eine private Schlüsseldatei mit einem UTF-8-Pfad.
connection-key-picker-error = Die private Schlüsseldatei konnte nicht ausgewählt werden: { $error }
connection-fingerprint = SHA256-Fingerabdruck
connection-host-placeholder = Hostname oder IP-Adresse
connection-fingerprint-placeholder = SHA256:… (optional)
connection-connect = Verbinden
connection-connecting = Verbindung wird hergestellt…
connection-preparing = Wird vorbereitet…
connection-cancel = Abbrechen
connection-invalid-host = Geben Sie einen gültigen Hostnamen oder eine gültige IP-Adresse ein.
connection-invalid-port = Der Port muss eine Zahl zwischen 1 und 65535 sein.
connection-enter-username = Geben Sie einen Benutzernamen ein.
connection-enter-password = Geben Sie ein Passwort ein.
connection-no-trust-store = Kein Benutzerordner gefunden. Geben Sie den SHA-256-Fingerabdruck des Servers ein.

## Host key verification

connection-verify-host = Hostschlüssel dieses Servers überprüfen
connection-server-address = Host: { $host }   Port: { $port }
connection-key-algorithm = Algorithmus: { $algorithm }
connection-verify-hint = Gleichen Sie den Fingerabdruck mit dem Serveradministrator ab. „Akzeptieren und speichern“ fügt den Schlüssel zu ~/.ssh/known_hosts hinzu.
connection-known-hosts-hint = Lassen Sie das Feld leer, um den Schlüssel mit ~/.ssh/known_hosts abzugleichen. Bei neuen Hostschlüsseln werden Sie um Bestätigung gebeten.
connection-reject = Ablehnen
connection-accept-once = Einmal akzeptieren
connection-accept-save = Akzeptieren und speichern

## Saved connections and credentials

connection-saved-profile = Gespeicherte Verbindung
connection-profile-title = { $name } · { $address }
connection-display-name = Anzeigename
connection-name-placeholder = Standard: user@host:port
connection-save = Verbindung speichern
connection-remember-password = Passwort merken
connection-save-hint = „Verbinden“ speichert das Profil vor dem Verbindungsaufbau. Gemerkte Passwörter werden im macOS-Schlüsselbund gespeichert.
connection-save-hint-windows = „Verbinden“ speichert das Profil vor dem Verbindungsaufbau. Gemerkte Passwörter werden in der Windows-Anmeldeinformationsverwaltung gespeichert.
connection-save-key-hint = „Verbinden“ speichert das Profil und den Pfad zum privaten Schlüssel vor dem Verbindungsaufbau. Die Passphrase wird nur für diese Verbindung verwendet.
connection-saved-password-hint = Gespeichert, falls Angaben übereinstimmen
connection-storage-unavailable = Gespeicherte Verbindungen sind nicht verfügbar.
connection-password-retry = Das gespeicherte Passwort konnte nicht verwendet werden. { $error } Geben Sie ein Passwort ein, um es erneut zu versuchen.
connection-password-missing = Das gespeicherte Passwort ist nicht verfügbar. Geben Sie ein Passwort ein.
connection-no-home = Ihr Benutzerordner wurde nicht gefunden.
connection-read-error = Gespeicherte Verbindungen konnten nicht gelesen werden: { $error }
connection-invalid-json = Ungültige Datei connections.json in Zeile { $line }, Spalte { $column }.
connection-profile-changed = Die gespeicherte Verbindung wurde geändert. Öffnen Sie den Verbindungsdialog erneut.
connection-enter-saved-password = Geben Sie das Passwort ein, das für diese Verbindung gespeichert werden soll.
connection-keychain-rollback = { $error }. Auch das gespeicherte Passwort konnte nicht wiederhergestellt werden: { $rollback }
connection-lock-error = Gespeicherte Verbindungen konnten nicht gesperrt werden: { $error }
connection-expected-directory = ~/.ITerm muss ein Verzeichnis sein
connection-save-error = connections.json konnte nicht gespeichert werden: { $error }
connection-invalid-keychain-password = Das gespeicherte Passwort ist nicht in gültigem UTF-8 kodiert.
connection-read-keychain = Das gespeicherte Passwort konnte nicht gelesen werden: { $error }
connection-write-keychain = Das gespeicherte Passwort konnte nicht aktualisiert werden: { $error }
connection-no-keychain = Auf dieser Plattform können Passwörter nicht gespeichert werden.
connection-windows-password-too-long = Die Windows-Anmeldeinformationsverwaltung erlaubt höchstens 2.560 UTF-8-Bytes pro Passwort. Deaktivieren Sie „Verbindung speichern“, um dieses Passwort nur einmal zu verwenden.

## Session errors

error-connection = Verbindung fehlgeschlagen.
error-timeout = Zeitüberschreitung beim Verbindungsaufbau.
error-authentication = Authentifizierung fehlgeschlagen. Überprüfen Sie Ihre Anmeldedaten.
error-host-key = Die Überprüfung des Hostschlüssels ist fehlgeschlagen.
error-host-key-help = Gleichen Sie den Fingerabdruck mit dem Serveradministrator ab.
session-window-closed = Fenster geschlossen.
session-lifecycle-overflow = Die Warteschlange für Terminalereignisse war voll. Die Sitzung wurde geschlossen.
session-input-full = Die Eingabewarteschlange ist voll. Senden Sie die Eingabe erneut.
session-input-too-large = Die Eingabe überschreitet 1 MiB. Senden Sie sie in kleineren Teilen.

## Saved connection picker

picker-title = Gespeicherte Verbindungen
picker-search = Nach Name, Host oder Benutzername suchen
picker-no-matches = Keine passenden Verbindungen.
picker-loading = Gespeicherte Verbindungen werden geladen…
picker-reload = Verbindungen neu laden
