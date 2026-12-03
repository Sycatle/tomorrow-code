---
id: 0002
title: Le core n'expose que des commandes et des événements JSON, sur un transport pluggable, avec un daemon sur socket Unix joint par SSH
status: accepted
spec: 1
paths: ["crates/tmrw-core/**", "crates/tmrw-tui/**", "crates/tmrw/**"]
---

## Context

Le mode direct et `tmrw -p` doivent démarrer en moins de 50 ms, donc sans aller-retour vers un
daemon. Le travail autonome doit pourtant survivre à la fermeture du TUI, tourner 24 h/24 sur un VPS,
accepter plusieurs clients (TUI, ACP, canaux, web, desktop, SDK) et ne jamais exposer de port réseau.

## Decision

`tmrw-core` est un gestionnaire de sessions qui ne se pilote que par messages :

- **Commandes :** des `Command` en entrée (créer, envoyer une intention, interrompre, trancher une
  décision…) ;
- **Événements :** un flux d'`Event` typés en sortie (texte en streaming, appel d'outil, décision, fin
  de tour…) ;
- **Format :** sérialisés en JSON serde, de style JSON-RPC.

Le transport est pluggable :

- en mode direct et en headless, le core tourne in-process et communique par des canaux tokio bornés ;
- le daemon (`tmrw daemon install`, service systemd utilisateur) sert les mêmes messages sur un socket
  Unix en 0600 dans `$XDG_RUNTIME_DIR`, avec vérification de l'uid du pair ;
- l'accès distant passe par un tunnel SSH vers ce socket (`tmrw remote add`). Aucun port TCP n'est
  jamais ouvert.

## Note (#55, #57)

Une paire de canaux par session : `Core::open(id, history)` rend un `Sender<Command>` et un
`Receiver<Event>` propres à la session, qui a aussi ses outils (fabrique `ToolFactory`) et son
répertoire de travail temporaire. Les commandes n'ont donc plus d'identifiant de session ; la reprise
passe l'historique à `open`. `Event::AssistantMessage` porte chaque message complet du modèle et
`Event::AccountSwitch` chaque changement de compte. Le runtime est multi-thread (2 à 4 workers),
les appels d'outils concurrents d'un même message s'exécutent en parallèle et l'interruption
s'étend aux outils et aux sous-agents.

## Amendement (2026-12-03, P3-1) : superviseur et ouvriers

Claude Code 2.1.330 sépare un superviseur et un processus ouvrier par session de fond, dans un PTY
(`claude logs`, `attach`, `daemon stop --keep-workers`, `respawn`). tmrw fait de même :

- **Superviseur :** `tmrw daemon run` (premier plan) ou le service systemd utilisateur. Un seul par
  utilisateur, tenu par un verrou (`$XDG_STATE_HOME/tmrw/daemon.lock`, qui porte son pid). Il sert
  JSON-RPC 2.0 en NDJSON sur `$XDG_RUNTIME_DIR/tmrw/daemon.sock` (0600, dossier 0700) et refuse
  tout pair d'un autre uid (SO_PEERCRED, `EPEERUID`). Une poignée de main échange la version : un
  client refuse un daemon plus ancien que lui. Son journal est `$XDG_STATE_HOME/tmrw/daemon.log`.
- **Ouvriers :** chaque session de fond est un `tmrw` interactif lancé par le superviseur dans un
  PTY. Un passage au fond reprend la session depuis le journal, sous le même id.
- **Premier plan et `-p` :** restent en processus, sans aller-retour vers le daemon (cible de
  50 ms) ; ils ne s'y connectent qu'en asynchrone, pour publier leur état.

Les `Command` et `Event` de `tmrw-core` passent tels quels sur le socket, en paramètres et
résultats des méthodes JSON-RPC.

## Alternatives considered

- **Daemon obligatoire, même pour le direct :** une seule topologie. Contre : un aller-retour et un
  cycle de vie à gérer dès la première commande, ce qui va contre la cible de démarrage.
- **Appels directs entre TUI et core :** le plus rapide à écrire. Contre : passer au daemon, à ACP ou au
  web demanderait de refaire toute l'interface.
- **Port HTTP ou WebSocket avec authentification :** pratique pour le web. Contre : une surface d'attaque
  réseau permanente, alors que SSH couvre le besoin.

## Consequences

- Le core se teste sans UI : on envoie des commandes et on lit des événements.
- `Command` et `Event` deviennent l'interface la plus stable du projet. Ils sont versionnés et restent
  sérialisables.
- Les canaux bornés imposent la backpressure : un client lent ralentit sa session, pas les autres.
- Le client web léger, la coque desktop et l'API HTTP avec son SDK sont des clients du même
  protocole. Ils écoutent seulement sur la boucle locale ou sur le socket, et on les joint par un
  tunnel (SSH ou Tailscale).
- `tmrw teleport` déplace une session entre deux daemons (journal, worktree, branche) par ce même
  protocole.
