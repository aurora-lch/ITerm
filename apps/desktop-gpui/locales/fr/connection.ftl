## Connection form

connection-new = Nouvelle connexion
connection-host = Hôte
connection-port = Port
connection-username = Nom d’utilisateur
connection-password = Mot de passe
connection-use-private-key = Utiliser une clé publique
connection-private-key = Fichier de clé privée
connection-choose-private-key = Choisir un fichier
connection-passphrase = Phrase secrète (facultative)
connection-enter-private-key = Choisissez un fichier de clé privée ou saisissez son chemin.
connection-private-key-encoding = Choisissez une clé privée dont le chemin est encodé en UTF-8.
connection-key-picker-error = Impossible de sélectionner le fichier de clé privée : { $error }
connection-fingerprint = Empreinte SHA256
connection-host-placeholder = Nom d’hôte ou adresse IP
connection-fingerprint-placeholder = SHA256:… (facultatif)
connection-connect = Se connecter
connection-connecting = Connexion en cours…
connection-preparing = Préparation…
connection-cancel = Annuler
connection-invalid-host = Saisissez un nom d’hôte ou une adresse IP valide.
connection-invalid-port = Le port doit être un nombre compris entre 1 et 65535.
connection-enter-username = Saisissez un nom d’utilisateur.
connection-enter-password = Saisissez un mot de passe.
connection-no-trust-store = Dossier de départ introuvable. Saisissez l’empreinte SHA-256 du serveur.

## Host key verification

connection-verify-host = Vérifier la clé d’hôte de ce serveur
connection-server-address = Hôte : { $host }   Port : { $port }
connection-key-algorithm = Algorithme : { $algorithm }
connection-verify-hint = Vérifiez cette empreinte auprès de l’administrateur du serveur. « Accepter et enregistrer » ajoute la clé à ~/.ssh/known_hosts.
connection-known-hosts-hint = Laissez ce champ vide pour vérifier la clé avec ~/.ssh/known_hosts. Vous devrez confirmer toute nouvelle clé d’hôte.
connection-reject = Refuser
connection-accept-once = Accepter une fois
connection-accept-save = Accepter et enregistrer

## Saved connections and credentials

connection-saved-profile = Connexion enregistrée
connection-profile-title = { $name } · { $address }
connection-display-name = Nom affiché
connection-name-placeholder = Par défaut : user@host:port
connection-save = Enregistrer la connexion
connection-remember-password = Mémoriser le mot de passe
connection-save-hint = « Se connecter » enregistre le profil avant la connexion. Les mots de passe mémorisés sont stockés dans le trousseau macOS.
connection-save-hint-windows = « Se connecter » enregistre le profil avant la connexion. Les mots de passe mémorisés sont stockés dans le Gestionnaire d’informations d’identification Windows.
connection-save-key-hint = « Se connecter » enregistre le profil et le chemin de la clé privée avant la connexion. La phrase secrète sert uniquement pour cette connexion.
connection-saved-password-hint = Enregistré si les informations correspondent
connection-storage-unavailable = Les connexions enregistrées sont indisponibles.
connection-password-retry = Impossible d’utiliser le mot de passe enregistré. { $error } Saisissez un mot de passe pour réessayer.
connection-password-missing = Le mot de passe enregistré est indisponible. Saisissez un mot de passe.
connection-no-home = Votre dossier de départ est introuvable.
connection-read-error = Impossible de lire les connexions enregistrées : { $error }
connection-invalid-json = Fichier connections.json non valide à la ligne { $line }, colonne { $column }.
connection-profile-changed = La connexion enregistrée a changé. Rouvrez la fenêtre de connexion.
connection-enter-saved-password = Saisissez le mot de passe à mémoriser pour cette connexion.
connection-keychain-rollback = { $error }. La restauration du mot de passe enregistré a également échoué : { $rollback }
connection-lock-error = Impossible de verrouiller les connexions enregistrées : { $error }
connection-expected-directory = un répertoire était attendu à l’emplacement ~/.ITerm
connection-save-error = Impossible d’enregistrer connections.json : { $error }
connection-invalid-keychain-password = Le mot de passe enregistré n’est pas encodé en UTF-8 valide.
connection-read-keychain = Impossible de lire le mot de passe enregistré : { $error }
connection-write-keychain = Impossible de mettre à jour le mot de passe enregistré : { $error }
connection-no-keychain = Le stockage des mots de passe est indisponible sur cette plateforme.
connection-windows-password-too-long = Le Gestionnaire d’informations d’identification Windows accepte au plus 2 560 octets UTF-8 par mot de passe. Décochez « Enregistrer la connexion » pour utiliser ce mot de passe une seule fois.

## Session errors

error-connection = Échec de la connexion.
error-timeout = Le délai de connexion a expiré.
error-authentication = Échec de l’authentification. Vérifiez vos identifiants.
error-host-key = Échec de la vérification de la clé d’hôte.
error-host-key-help = Vérifiez l’empreinte auprès de l’administrateur du serveur.
session-window-closed = Fenêtre fermée.
session-lifecycle-overflow = La file d’événements du terminal a débordé. La session a été fermée.
session-input-full = La file d’attente des saisies est pleine. Réessayez d’envoyer cette saisie.
session-input-too-large = La saisie dépasse la limite de 1 Mio. Envoyez-la en plusieurs parties.

## Saved connection picker

picker-title = Connexions enregistrées
picker-search = Rechercher par nom, hôte ou nom d’utilisateur
picker-no-matches = Aucune connexion correspondante.
picker-loading = Chargement des connexions enregistrées…
picker-reload = Recharger les connexions
