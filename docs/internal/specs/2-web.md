---
id: 2
title: Client web tmrw, direction produit et interface
status: draft
size: L
paths: ["web/**"]
parent: 1
updated: 2026-12-03
---

# Client web tmrw

Ce document décrit l'état actuel de la direction produit du client web. On le corrige à chaque décision,
dans la même modification que les maquettes. `docs/internal/decisions.md` garde l'historique daté (le pourquoi au
moment du choix). Ici, on ne trouve que ce qui est en vigueur, avec la raison quand elle compte.

Les maquettes `web/mockups/` illustrent ce document. Si une maquette et ce texte divergent, le texte fait
foi, et l'écart va dans « Écarts connus » (§ 10) jusqu'à correction.

## 1. Rôle

- **Cockpit de supervision et de pilotage, plus un espace de travail léger.** On y voit ce qui attend
  l'humain, ce qui avance et ce qui a été livré. On tranche, on lance, on règle. L'espace projet
  remplace VSCode pour naviguer, éditer légèrement et lancer les TUI d'agents (`claude`, `codex`, `tmrw`,
  shell) dans des terminaux persistants.
- **Le web couvre tout le TUI** (décision du 2026-12-02). Toute fonction du TUI existe dans le web : conversation
  complète, commandes slash, `@`, `!`, `#`, dialogues (permissions, questions, plan), panneaux, raccourcis. La forme
  suit le support : le `!` du TUI devient un terminal xterm, `$EDITOR` devient CodeMirror. Le sens inverse n'est pas
  exigé : les pages de pilotage (Vue, Objectifs, Capacité, Journal, PR, Code) restent propres au web.
  - Toute action est une commande du core. Un test échoue si une commande du TUI n'a pas sa liaison web ; une PR
    qui ajoute une fonction au TUI la livre dans le web dans la même PR.
  - **Sessions du terminal** (décidé le 2026-12-04) : une session lancée au TUI est suivie dans le web comme une
    session du daemon, avec deux clients : récit (repris du journal si la page s'ouvre en cours de route), prompts et
    réponses depuis le web, prompt du web affiché au terminal. Les projets incluent tous les dossiers du journal.
  - **Contrat des commandes de session** (décidé le 2026-12-03) : la commande du core passe telle quelle,
    `Command::Session { session, command }` de `tmrw-web-types` la transporte sans traduction (aucun doublon web).
    `ts-rs` est dérivé sur `tmrw_core::Command` derrière la feature `ts` de `tmrw-core`. Côté front,
    `web/app/src/core/bindings.ts` est un `Record` exhaustif sur le `type` des commandes, qui nomme le geste web de
    chacune : une variante sans entrée est une erreur de typage. Un test Rust de la crate `tmrw` fait un `match`
    exhaustif des variantes de `Command` et échoue si l'une n'a pas d'entrée dans `bindings.ts`. Les actions d'hôte du
    TUI (`Switch` : resume, clear, modèle ; login, config) suivent la même règle dès qu'elles sont des commandes du
    protocole du daemon.
  - **Inventaire :** la matrice « TUI → web » de `docs/internal/parity.md` liste chaque fonction du TUI, les données du core
    qui la portent, sa forme web et son état.
  - **Touches** (décidé le 2026-12-03) : touches uniques hors du champ de saisie, mêmes lettres que le TUI à
    l'intérieur des vues (détail § 5.6). Rien n'entre en conflit avec le navigateur.
- **Stack** (cadrée le 2026-11-30) :
  - **Serveur :** Rust, `axum` sur le runtime tokio du core, dans une crate `tmrw-web` que le daemon
    appelle. Écoute sur 127.0.0.1 seulement, port fixe réglable (`web.port`) ; chaque appareil est appairé et
    porte un cookie d'appareil (§ 5.15) ; téléphone par Tailscale ou tunnel SSH.
  - **Front :** TypeScript et Solid, compilé par Vite et embarqué dans le binaire (`rust-embed`). Un
    seul binaire, sans CDN. Les jetons de `style.css` sont repris, sans Tailwind. Solid parce que sa
    réactivité fine applique un delta au seul nœud concerné (50 sessions en direct, frappe ≤ 16 ms).
  - **Transport :** événements en SSE (deltas, reprise par `Last-Event-ID`), commandes en POST HTTP,
    terminaux en WebSocket (frappe bidirectionnelle à faible latence).
  - **Contrat :** types TypeScript générés depuis les types Rust du core (`ts-rs`), jamais écrits à
    la main.
  - **Multi-hôte :** le navigateur ne parle qu'au daemon local, qui fédère les hôtes joints. Une seule
    authentification, un seul appairage du téléphone.
    « Nouvelle session » affiche l'hôte routé (hôte préféré du projet ou du groupe, sinon le plus de
    places libres, le poste d'abord) dans un sélecteur modifiable avant le départ (`GET /api/route?p=`).
  - **Bibliothèques :** CodeMirror 6 pour l'éditeur, xterm.js pour les terminaux, PTY côté daemon.
  - **Build :** le front se compile à part ; sans lui, le binaire se construit sans le web (feature
    `web`). `cargo build` n'exige donc pas Node.
  - **Sobriété** (cibles proposées le 2026-11-30, mesurées au banc avec les autres dès que le web
    existe) :
    - **Daemon :**
      - le serveur web inactif ajoute ≤ 2 Mo de mémoire résidente ;
      - chaque client connecté coûte ≤ 256 Ko (file SSE bornée) ;
      - un client trop lent est coupé puis resynchronisé, il ne fait jamais grossir le daemon ;
      - le relais vers les autres hôtes transmet le flux sans le recopier ;
      - le front pré-compressé en brotli au build ajoute ≤ 1,5 Mo au binaire, et le daemon le sert
        depuis la mémoire statique, sans compression à la volée.
    - **Navigateur :**
      - la Vue charge ≤ 60 Ko de JS compressé ;
      - CodeMirror et xterm.js ne se chargent que dans Code et dans les terminaux ;
      - les polices sont réduites aux glyphes utilisés.
    - **Mémoire de la page :**
      - un onglet sur la Vue tient ≤ 30 Mo de tas avec 50 sessions ;
      - les listes sont virtualisées et le journal est lu par pages ;
      - la page ne garde que la fenêtre visible, le daemon garde l'état.
    - **Terminaux :** l'historique d'un terminal reste dans le daemon ; xterm ne garde que 5 000
      lignes, et un terminal masqué sort du DOM.
    - **Onglet caché :** le flux SSE se coupe après 30 s, puis l'onglet reprend par instantané et
      deltas à son retour. C'est aussi pour la batterie du téléphone.
    - **Rendu :** un lot de deltas s'applique en ≤ 16 ms ; le premier rendu utile prend ≤ 1 s sur un
      téléphone moyen par Tailscale.
  - **PWA :** installable sur desktop et téléphone.
    - Manifest (icônes Horizon maskable, `display: standalone`, `theme_color` suivant le thème).
    - Service worker écrit à la main, sans Workbox : précache du shell versionné par hash, réseau d'abord
      pour l'API, jamais de cache des flux SSE ni WebSocket, mise à jour silencieuse au lancement suivant.
    - Hors ligne : le shell vient du cache, le dernier instantané est grisé (§ 6.3).
    - Il faut un contexte sécurisé : `localhost` suffit ; sur téléphone, `tailscale serve` (HTTPS) ou un
      tunnel TLS, à documenter dans Système > Appareils.
    - Pas de Web Push (§ 6.4, aucun service tiers) : titre, favicon, ntfy, e-mail, plus le badge d'icône.
  - **Légèreté, priorité absolue** (resserre la sobriété ci-dessus, bloquant au build dès le lot W0) :
    - la Vue charge ≤ 45 Ko de JS (relevé de 40 le 2026-12-04) et ≤ 14 Ko de CSS compressés (coque et Vue ; les autres pages chargent le leur) ; seul Solid est en dépendance runtime,
      routeur maison, icônes Lucide inline ;
    - HTML et CSS critique inline, JS différé, découpage par route, deux polices au premier écran ;
    - premier rendu utile ≤ 300 ms en local, ≤ 1 s sur téléphone ; aucune tâche longue > 50 ms ;
    - animations en `transform` et `opacity` seulement ;
    - assets brotli embarqués, `immutable` sur les fichiers hachés, ETag sur le shell ;
    - `scripts/budget.ts` dans `pnpm check` ; banc front (LCP, TBT, tas à 50 sessions, latence de frappe)
      comparé à une base dans `bench/baseline/`, régression > 5 % bloquante.
  - **Calendrier :** après la TUI quotidienne, avec le daemon (tranche 4), branché sur les vrais
    événements dès le premier jour. Les maquettes restent la référence d'interface d'ici là.
- **Langue :** maquettes en français. Le produit aura le catalogue EN (défaut) et FR.

## 2. Principes

Chaque écran est jugé sur ces principes, dans cet ordre :

1. **Contrôle.** L'utilisateur sait toujours ce que fait l'agent et peut agir à tout moment. Rien
   d'irréversible n'arrive sans être annoncé.
2. **Travail montré, pas activité.** Le récit parle en intentions et en résultats. Chaque tour finit par
   un bilan (changé, prouvé, coût, temps). Une attente est toujours expliquée.
3. **Strict nécessaire, le reste à la demande.** Même zoom partout : une ligne, puis le résumé, puis le
   brut.
4. **Performance.** L'interface ne ralentit jamais, et chaque bloc a un plafond de hauteur (la Vue reste à environ
   1,7 écran quelle que soit la charge ; au-delà, on renvoie vers Sessions, Objectifs ou Journal) :
   - rendu virtualisé ;
   - une page tient 50 sessions en direct ;
   - frappe ≤ 16 ms pendant un flux.

Ils se traduisent par des règles d'interface :

- **Pilotage par exception :** la page d'accueil répond à « qu'est-ce qui m'attend ? ». Écran calme
  quand rien ne cloche.
- **Charge cognitive minimale :** une question par écran, une action principale par élément, résumé par
  défaut.
- **Annuler plutôt que confirmer :** une action réversible part tout de suite, avec un toast « Annuler »
  (5-6 s). Ce qui ne se défait pas d'un clic (fusion dans `main` : revert seulement) le dit avant le
  geste.
- **Tout est configurable, rien n'est obligatoire à configurer :** valeurs par défaut prudentes,
  autonomie élargie par confiance gagnée (§ 3.5) plutôt que par formulaire.
- **Ne pas imposer de processus :** tmrw lit l'organisation de l'utilisateur (tracker, backlog, skills),
  il ne la remplace pas.

## 3. Modèle produit

### 3.1 Hiérarchie

Hôte (où ça tourne) et groupe → projet → objectif → ticket → session (décision du 2026-12-06, « Projets, groupes
et hôtes » de `docs/internal/decisions.md`, qui prime sur ce paragraphe).

- **Groupe :** dossier du workspace qui contient au moins deux projets, ou org GitHub ; proposé puis confirmé. Il
  porte contexte partagé, objectifs multi-dépôts, budget, places, couleur et lien d'org.
- **Projet (complément) :** identifié par son dépôt (remote git), une copie par hôte ; liste explicite, jamais un
  dossier conteneur.

- **Hôte :** une machine où tourne le daemon `tmrw`, par exemple le poste local, un VPS ou une machine
  sur Tailscale.
  - Elle a des places d'agents, et ses ressources sont surveillées.
  - Elle rejoint la flotte par `tmrw remote add <hôte>` (pont SSH, sans code ni jeton).
- **Projet :** un dossier local sur un hôte, avec ou sans git ni GitHub.
  - Un projet sans GitHub fonctionne entièrement : tickets dans un fichier du dépôt, livraisons en
    branches locales.
- **Workspace :** le dossier racine des projets, par défaut `~/Workspace` et réglable. Il sert de cible
  « Tout le workspace » pour les actions qui touchent tous les projets.

### 3.2 Trois concepts au quotidien

L'utilisateur manipule **projet, travail, décision**. Le reste reste visible au zoom :

- objectif : un regroupement venu du tracker ;
- session : le détail d'un travail ;
- compte : choisi par le Router ;
- worktree et sous-agents.

### 3.3 Objectifs et tickets : tmrw n'est pas un tracker

- **Tickets :** ils restent là où vit le projet. Les adaptateurs lisent et écrivent :
  - un fichier du dépôt par défaut (`docs/backlog.md`, ou le chemin `tickets.source` de `.tmrw/tmrw.jsonc`) ;
  - GitHub Issues (jalons, sous-issues) ;
  - GitHub Projects v2, Linear et GitLab plus tard (tranche 7) : affichés « bientôt » à la connexion.

  tmrw ne copie pas les tickets : la source fait foi. Il garde au journal une observation par changement vu à la
  synchronisation, en ajout seul, d'où le cockpit hors ligne, le rythme et le digest. Une modification faite dans
  le tracker apparaît à la synchronisation.
- **Epic :** un ticket parent, sans entité propre : une issue GitHub qui a des sous-issues, un item du backlog qui a
  une sous-liste. Son avancée vient de ses enfants livrés.
- **Objectif :** c'est un jalon qui existe déjà (milestone, itération, projet Linear, section du
  backlog). tmrw y ajoute seulement une surcouche : enveloppe, pilote automatique, prévision.
- **Avancement :** il se compte en tickets livrés avec preuves (PR fusionnée, critères vérifiés).
- **Prévision :** le rythme des 14 derniers jours, appliqué à ce qui reste. Rien à estimer à la main.
  - Santé à trois états : dans les temps, à risque (fin prévue après la cible), bloqué.
  - Alerte de dérive dès que la fin prévue dépasse la cible de 2 jours (réglable).
  - L'alerte propose des **leviers**, rangés du moins coûteux au plus coûteux : changer de compte ou de
    modèle, plus de parallélisme, repousser la cible.
- **Découpage :** libre. Chacun s'organise comme il veut (skills, à la main, agent). tmrw lit le
  résultat et n'entre pas en conflit avec les skills de l'utilisateur.
- **Sans source de tickets :** un projet peut n'en avoir aucune (ni fichier de backlog, ni GitHub, ni Linear).
  Il fonctionne alors par sessions manuelles, avec le niveau d'autonomie complet (§ 3.5). Objectifs et Tickets
  restent visibles, avec un état vide qui propose de connecter une source : lire `docs/backlog.md` s'il existe,
  en créer un dans le dépôt, connecter GitHub ou Linear. tmrw ne fabrique jamais de tickets à la place de
  l'utilisateur. À l'ajout d'un projet, il détecte la source (backlog, milestones, Projects).

### 3.4 Enveloppe et pilote automatique

Le pilote automatique et l'enveloppe par objectif **exigent une source de tickets** et au moins un objectif : ils
enchaînent des tickets. L'autonomie (§ 3.5), elle, règle les permissions de toute session, avec ou sans ticket.

- **Enveloppe :** ce que les agents peuvent faire seuls sur un projet ou un objectif.
  - Autonomie, et ce qui revient toujours à l'humain.
  - Budget par session, comptes, parallélisme, créneau, échéance.
  - Les réglages d'une session sont des dérogations à l'enveloppe.
  - Une décision hors enveloppe est marquée comme telle dans « T'attend ».
- **Pilote automatique par objectif :**
  - Modes : `auto`, `nuit` (créneau, par défaut 22:00 → 07:00) ou `manuel`.
  - Il enchaîne les tickets dans l'enveloppe.
  - Il s'arrête après 3 échecs d'affilée ou si le budget est dépassé.
  - Un interrupteur global met tout en pause ; les sessions finissent leur pas.

### 3.5 Autonomie

Elle ne dépend ni des objectifs ni des tickets : on la règle par projet, puis par session, que le projet ait une source
de tickets ou non. Sans ticket, une livraison est une branche ou une PR dont les preuves viennent des règles du projet
(tests, CI), pas d'un critère de ticket.

- **Trois niveaux, avec ce vocabulaire partout :**
  - **Prudent :** chaque action risquée est demandée.
  - **Équilibré :** questions groupées dans « T'attend », puis l'agent avance seul dans les règles ;
    livraison avec preuves.
  - **Autonome :** l'agent avance seul jusqu'à la livraison.
- **Correspondance retenue (réglage `autonomy`, projet, la session y déroge) :** Prudent = `default`, Équilibré =
  `acceptEdits` (le reste passe par le juge selon son mode, puis par l'inbox), Autonome = `bypassPermissions` avec
  sandbox (jamais posé par un fichier de projet). `permissions.defaultMode` et `--permission-mode` l'emportent.
  Rien de neuf dans la politique : la frontière et l'irréversible s'appliquent à tous les niveaux.
- **Toujours à l'humain, quel que soit le niveau :** une liste éditable. Par défaut : fusion dans `main`,
  nouvelle dépendance, réseau hors liste, secrets, `push --force`.
- **Confiance gagnée :**
  - tmrw observe les décisions et, après une série acceptée sans retouche (10 par défaut), propose
    d'élargir : « 12 fusions vertes acceptées sans retouche : je fusionne seul ? » ;
  - la réponse est oui ou non ;
  - ce qui a été appris s'affiche (« Appris : … ») et se révoque d'un clic.
- **Modes de permission d'une session :** ceux du core, dans les mots de Claude Code : défaut (« manual mode »),
  acceptEdits, plan, bypassPermissions, et auto quand le juge décide. Ils sont distincts du niveau d'autonomie.
- **Au lancement** (décidé le 2026-12-03) : une session web part dans `permissions.defaultMode`, comme le TUI, et la
  pastille de mode propose les modes du core. La pastille Autonomie et les trois niveaux ci-dessus restent masqués
  jusqu'à l'inbox (phase 3) et au moteur (phase 4), qui leur donnent un sens : aucune correspondance provisoire
  entre niveau et mode.

### 3.6 Comptes et capacité

- **Types de comptes :**
  - **abonnement :** fenêtres 5 h et 7 j, exprimées en % ;
  - **clé API :** dépense en $ sur un budget mensuel ;
  - **quota de requêtes :** Gemini CLI, en requêtes par jour.
- **Règle d'affichage :** la capacité se lit en part de capacité (%), pas en dollars, sauf pour les clés
  API. L'équivalent en $ d'un abonnement reste secondaire.
- **Bascule automatique :**
  - un compte passe la main au suivant à 85 % de sa fenêtre 5 h ;
  - l'ordre des comptes est réglable ;
  - une réserve personnelle est gardée sur chaque abonnement (10 %, pour Claude Code et claude.ai).
- **Quand tout est plein :** attendre la fenêtre suivante (défaut), mettre en pause et prévenir, ou
  passer sur une clé API.

### 3.7 Parallélisme

- **Places d'agents :**
  - un plafond auto global (8) ;
  - un plafond par projet et par objectif ;
  - un nombre de places par hôte ;
  - un multiplicateur la nuit (×2).
- **Au-delà du plafond :** la session part **en file** et le dit (« démarre dès qu'une place se libère,
  vers 15:10 »). « Lancer maintenant » la démarre une fois au-delà du plafond, à la main.
- **Ordre de la file :** par impact (défaut), par échéance ou premier arrivé.
- **Une session = un worktree.** L'agent travaille dans son worktree, l'humain dans sa copie : aucun
  conflit avant la fusion.

### 3.8 Extensions

- **Découverte :** skills, agents, MCP, hooks et instructions sont découverts dans `~/.claude`, dans
  le `.claude/` du dépôt et dans les plugins.
- **Contexte :** l'interface ne propose que les extensions actives dans le contexte courant : portée
  utilisateur, plugins, et celles du projet courant. Une extension se désactive par projet.
- **Saisie :** `/` ouvre les skills puis les commandes natives (un skill masque la commande du même
  nom). `@` ouvre les agents puis les fichiers et symboles.

### 3.9 Portée des réglages

- **Portées servies** (décidé le 2026-12-03) : celles de `/config`, qui existent déjà : utilisateur → projet →
  local. La valeur la plus proche gagne. Hôte, objectif et session s'ajoutent quand le remote et les objectifs
  existent (chaîne cible : utilisateur → hôte → projet → objectif → session).
- **Affichage :** chaque réglage dit « hérité de X » ou « modifié ici · rétablir ». Le schéma est celui de
  `tmrw-config`, le même que `/config`.
- **Stockage, en JSONC :**
  - utilisateur : `~/.config/tmrw/tmrw.jsonc` ;
  - projet : `<projet>/.tmrw/tmrw.jsonc` ;
  - local (personnel, hors git) : `<projet>/.tmrw/tmrw.local.jsonc`.
- La vue « Fichier » montre le JSONC de la portée choisie. L'écriture passe par le code de `/config`, qui garde
  les commentaires.

## 4. Navigation

### 4.1 Contexte

- **Sélecteur :** il est en tête du menu.
  - Choix par défaut : « Tous les projets », la vue globale.
  - Puis les projets, regroupés par hôte : point vert ou gris selon l'hôte, projets d'un hôte hors ligne
    désactivés.
  - Chaque ligne montre le chemin, GitHub et l'état (attend ou nombre au travail), plus un raccourci
    vers l'espace projet.
- **Portée :** le contexte filtre toutes les pages. Il vient de `?p=`, sinon du dernier choix. Un groupe est un
  contexte comme un projet : `?p=` reçoit son id et les pages gardent ses projets ; le rail montre alors ses réglages
  (couleur, budget de session, places d'agents ; la valeur la plus proche gagne : projet, puis groupe, puis
  utilisateur).
- **Pied du sélecteur :** « Nouveau projet » et « Hôtes ».
- **Nouveau projet :** une modale à trois onglets. Le pied choisit l'hôte, parmi les hôtes en ligne.
  - Nouveau dossier dans le workspace : git initialisé, dépôt GitHub privé en option, CLAUDE.md de
    départ.
  - Dossier existant : tmrw détecte git, GitHub, `.claude/`, CLAUDE.md, milestones et backlog.
  - Cloner depuis GitHub.

### 4.2 Menu

Le squelette est le même dans les deux contextes ; seul le contenu change.

| Groupe | Vue globale | Dans un projet | Touche |
|---|---|---|---|
| Piloter | Vue, Objectifs, Tickets, Sessions | idem, filtrés | `g a` `g o` `g t` `g e` |
| Projets | liste des projets avec leur état, « Nouveau projet » | — | |
| Construire | — | Code, Pull requests, Extensions | `g k` `g p` `g x` |
| Projet | — | Journal du projet, Réglages du projet | |
| Pied | Capacité, Journal, Réglages, Système | sous « Global » : Capacité, Système | `g c` `g j` `g r` `g y` |

- **Compteurs :**
  - Vue : décisions en attente, en pastille pleine ; elles s'affichent aussi en « (n) » dans le titre
    de l'onglet.
  - Objectifs : nombre d'objectifs actifs.
  - Sessions : nombre au travail, en sarcelle.
  - Projets : point « t'attend », sinon le nombre au travail, sinon le mode (`prudent`, `nuit`).
  - Pull requests : nombre de PR ouvertes.
- **Pages filles :** une page fille allume l'entrée de sa parente : session → Sessions, livraison → Pull
  requests, objectif → Objectifs.

### 4.3 Formats

- **Desktop :** menu de 224 px ; sous 1100 px, rail compact de 60 px. L'espace projet force le rail
  compact.
- **Téléphone (≤ 640 px) :** barre d'onglets en bas, avec Vue (compteur), Sessions, Lancer (bouton
  central), Journal et Plus. « Plus » ouvre une feuille listant toutes
  les pages, groupées comme le menu, avec une ligne de recherche (palette) en tête.
- **Palette Ctrl-K :**
  - elle cherche pages, projets, actions (nouvelle session, appairer, thème), sessions et comptes
    (« Basculer sur… ») ;
  - navigation au clavier : ↑ ↓ ↵ Échap.
- **Raccourcis globaux :** `Ctrl-K`, `g` + lettre, `n` pour une nouvelle session, `/` pour la saisie de
  la Vue. Ils sont inactifs dans un champ.
- **Indicateurs vivants :** le favicon et le logo passent en sarcelle quand un agent travaille. Le titre
  de l'onglet porte le nombre de décisions.

## 5. Pages

Deux gabarits, centrés : large (1180 px) pour la supervision, lecture (860 px) pour les pages longues à
lire. L'espace projet et la session utilisent toute la largeur.

### 5.1 Vue (accueil)

Elle répond à trois questions : qu'est-ce qui m'attend, qu'est-ce qui avance, qu'est-ce qui a été livré ?
Environ 90 % des visites passent par elle.

- **Bloc « Planifié » :** colonne latérale, au-dessus des comptes, absent sans routine :
  - les 3 prochains tirs (quand, tâche, horaire en clair) ;
  - puis les routines dont le dernier run a échoué, chacune ouvrant la session en échec ;
  - « Tout voir » ouvre Sessions filtrée sur Planifiées. Au TUI, `tmrw agents` montre le même bloc sous la liste
    (Tab y passe le curseur : Entrée lance, d supprime).
- **En-tête :**
  - le titre est la période ;
  - le sélecteur de période est un menu déroulant, pas des boutons ;
  - l'interrupteur « Pilote auto » est global.
- **Périodes :**
  - Aujourd'hui (défaut), Depuis ta visite (proposée après une absence), 7 derniers jours, 30 derniers
    jours ;
  - Depuis ta visite est le digest : proposée après au moins 2 h sans saisie sur aucun client (seuil réglable),
    rédigée sans LLM, avec le même contenu que le digest du TUI et `tmrw digest --since` ;
  - chaque option affiche sa plage et le nombre de livrés ;
  - la période n'est pas mémorisée : chaque visite revient à Aujourd'hui ;
  - clavier : ↓ ouvre le menu, 1-4 choisit, Échap ferme.
- **Ce que la période change :** les indicateurs (livré, quota), le fil et le livré. « T'attend »,
  « Travail », « Comptes » et « Agents au travail » restent en direct.
- **Saisie unique**, en tête de page (§ 6.1). Elle est repliée sur une ligne jusqu'au focus.
- **Quatre indicateurs :**
  - Livré, avec les échecs réparés seuls ;
  - Agents au travail ;
  - T'attend, avec le temps humain estimé (« environ 6 min de toi ») ;
  - Quota.
- **T'attend :** une file unique de décisions, classée **par impact**.
  - Types de décision : livraison, cadrage, budget, dérive, confiance, permission, question.
  - Chaque ligne a une action principale au libellé propre (« Fusionner », « Répondre », « Basculer sur
    pro »…).
  - Les actions simples se tranchent sur la ligne, avec annulation. Cadrage et dérive ouvrent le
    tiroir.
  - Clavier : `J` `K` pour parcourir, `↵` ouvre, `X` sélectionne. La sélection multiple ouvre une barre
    d'actions groupées : accepter la proposition, plus tard.
  - **Sous forte charge :**
    - la file montre les 7 décisions à plus fort impact (5 sur téléphone) ;
    - le reste tient sur **une ligne** sous la liste : « 138 de plus » et une puce par type (Permissions 23, Questions 23…), chacune
      ouvrant la liste filtrée, avec à côté son action groupée (« Autoriser les 23 ») ;
    - quand une permission revient pareille 5 fois, tmrw propose d'en faire une règle ;
    - la page ne s'allonge jamais : « Tout voir » ouvre le reste dans un cadre de 8 lignes à scroll interne et
      **virtualisé** (36 ou 200 décisions ne coûtent que quelques lignes de DOM) ; sur téléphone, pas de scroll
      imbriqué, « Tout voir » ouvre la « file complète » en plein écran ;
    - au-delà de 7 décisions, des puces filtrent (Tout, Livraisons, Permissions, Questions, Hors enveloppe, avec
      compteurs) ;
    - clavier : `J` `K` font défiler la ligne en vue, `A` accepte la proposition (jamais une livraison : la
      fusion passe par `↵`), `X` sélectionne, `Maj-X` sélectionne la plage ;
    - une décision qui arrive pendant la lecture (pointeur sur la file, ligne active ou sélection en cours) attend
      dans une pastille « n nouvelles » au lieu de pousser les lignes.
- **Tiroir de décision** (plein écran sur téléphone) : le contenu dépend du type.
  - Livraison : preuves et avertissement d'irréversibilité.
  - Cadrage : questions à choix, la recommandée présélectionnée.
  - Budget : jauges des comptes.
  - Dérive : leviers chiffrés.
  - Confiance : la série observée et ses conditions.
- **Travail :**
  - les objectifs actifs (pilote non coupé, ou santé non bonne), triés bloqué > à risque > dans les
    temps, 4 au plus (« n autres objectifs » renvoie à Objectifs) ;
  - pour chacun : progression, prévision, échéance et interrupteur de pilote ;
  - les 2 premiers montrent leurs 3 sessions les plus actives (au travail, puis en file, puis en pause) avec leur
    couloir de temps sur 2 h et une ligne « +26 sessions · 12 au travail · 9 en file » qui ouvre Sessions filtrée sur
    l'objectif ; les autres n'ont que cette ligne de synthèse ;
  - les sessions finies ou en échec n'y figurent pas, et celles qui attendent l'humain sont dans T'attend.
- **Comptes :**
  - une ligne par compte, ambre à partir de 85 % ;
  - un interrupteur « Bascule auto entre comptes ».
- **Fil :** les événements datés de la période.
- **Premier lancement :**
  - écran « Bienvenue » en 4 étapes ;
  - le compte Claude Code et ses habitudes (CLAUDE.md, skills, agents, MCP, permissions) sont repris
    avant de demander un projet ;
  - ensuite : ajouter un projet, puis première session ;
  - la première étape reprend l'écran du terminal (L13-4) : une liste par outil trouvé (Codex, Gemini
    CLI, Cursor, opencode) de ce qui sera importé, tout coché, puis la connexion à l'abonnement si
    aucun compte n'est trouvé ; « Importer et se connecter » fait les deux, « Passer » ferme :

    ```
    Bienvenue dans tmrw · Entrée importe et connecte · Espace coche · Échap passe
    À importer
      [x] Codex
          MCP server ~/.codex/config.toml -> github in user config
          command ~/.codex/prompts/review.md -> ~/.claude/commands/review.md
      [x] Cursor
          rule .cursor/rules/style.mdc -> .claude/rules/style.md

      [x] Se connecter avec l'abonnement Claude
    ```

### 5.2 Objectifs

La page répond à : mes objectifs tiendront-ils leur date, et lequel demande mon attention ?

- **Vue Cartes** (défaut) :
  - filtres projet et Actifs ou Tous, tri par santé ;
  - une phrase de synthèse (« 3 dans les temps, 1 à risque, 1 bloqué ») ;
  - chaque carte montre la progression, la prévision hachurée si l'objectif est à risque, et « prévu X ·
    cible Y » ;
  - elle donne aussi la raison en une ligne : le blocage, le levier le moins coûteux, ou les agents au
    travail ;
  - elle porte un interrupteur de pilote.
- **Vue Calendrier :**
  - un couloir par objectif : fait, prévision, cible (rouge si dépassée) ;
  - dessous, la capacité des comptes par jour avec un seuil d'alerte.

### 5.3 Objectif

La page répond à : où en est-il, pourquoi il dérive, que dois-je décider, que feront les agents seuls ?

- **Phrase de synthèse** avec la cause chiffrée : « le rythme est passé de 1,4 à 0,6 ticket par jour ».
  Si l'objectif est bloqué, elle donne la cause et le bouton « Répondre ».
- **Leviers**, seulement si l'objectif est à risque : chacun avec la fin projetée et « Appliquer ».
- **Rythme :** les tickets fermés par jour sur 14 jours, avec la moyenne.
- **Tickets :** par statut (T'attend, En cours, En pause, À faire, Livrés), avec la référence au tracker.
- **Règles :** un résumé en lecture de l'enveloppe, chaque ligne marquée « hérité de » ou « modifié
  ici ». On y trouve aussi les lignes « Appris ». Le bouton « Régler » ouvre Réglages à la portée de
  l'objectif.
- **Fil d'avancée** de l'objectif.

### 5.4 Tickets

La page répond à : qu'y a-t-il à faire, et qui s'en occupe ?

- **Sources :** chacune affiche son état de synchronisation, par exemple « GitHub Issues · synchronisé
  il y a 2 min » ou « docs/backlog.md · lu à l'instant ». GitHub Projects, Linear et GitLab sont proposés à la
  connexion avec la mention « bientôt ».
- **Filtres :** texte (titre, #numéro, label), objectif, et qui (Tous, Agents, Toi).
- **Groupes :** T'attendent, En cours, En pause, À faire, Livrés.
- **Ligne :** objectif, responsable (toi ou le compte de l'agent), action. L'action est « Confier à un
  agent » (en file, il démarre dès qu'une place se libère) ou « Session ».
- **Epics :** un ticket parent montre l'avancée de ses enfants et se déplie sur eux.
- **Écriture :** « Nouveau ticket » écrit dans la source du projet (issue GitHub ou ligne du backlog). Sinon tmrw
  n'écrit que des états : à la prise, label `tmrw:working` et responsable ; à la livraison, case cochée ou issue
  fermée (`Closes #n` de la PR fusionnée) ; réouverture si la livraison est annulée. Jamais de commentaire
  automatique.

### 5.5 Sessions

La page répond à : qui travaille où, qui attend, et qu'est-ce qui part ensuite ?

- **Places par projet :**
  - occupées sur le plafond, en jauge ;
  - « plein · la file attend », ou au-delà « N lancée au-delà, à la main » ;
  - plus la charge de l'hôte (places totales, processeur).
- **Groupes :** T'attendent, Au travail, En file (dans l'ordre de départ), En pause, À relancer (avec le
  diagnostic de l'agent), Finies aujourd'hui.
- **Filtres :** par état et par compte, plus « Planifiées » (visible dès qu'une routine existe, `?f=planned`) :
  - chaque routine y est une carte : son horaire, son prochain tir, ses 5 derniers runs (heure, issue, coût),
    chaque run ouvrant sa session ;
  - actions : Lancer (une session en arrière-plan), Suspendre / Reprendre, Supprimer.
- **Ligne :** worktree, compte, durée. Les actions apparaissent au survol :
  - Pause ;
  - Terminal ;
  - ↑ dans la file ;
  - Lancer maintenant ;
  - Reprendre ;
  - Relancer ;
  - Trancher.

### 5.6 Session

La page répond à : que fait l'agent, ça avance, comment le réorienter ou l'arrêter ?

- **En-tête :**
  - état et titre, « Annuler le tour », « Interrompre » (Échap), panneau (`P`) ;
  - méta : branche, projet, ticket, contexte %, cache %, coût (% de fenêtre ou $).
- **Récit :**
  - un tour = le message de l'humain, l'intention de l'agent, puis les étapes repliées avec leur
    résumé ;
  - les étapes : raisonnement, Grep, Read, Edit, Bash ;
  - les diffs et les commandes en cours sont ouverts ; un échec reste ouvert ;
  - les diffs sont unifiés, avec une bascule côte à côte ;
  - chaque tour finit par un **bilan** : fichiers, tests, temps, coût.
- **Équipe :**
  - les sous-agents, en une ligne de synthèse dépliable au-dessus de la saisie ;
  - le bloc est masqué quand le panneau est ouvert, puisque le panneau la montre déjà.
- **Saisie :**
  - le même composant (§ 6.1), avec les pastilles modèle et effort, compte, permissions ;
  - envoi en « Réorienter » (pris en compte au prochain point sûr) ou « Mettre en file » (envoyé à la
    fin du tour) ;
  - les messages en attente sont visibles au-dessus de la saisie.
- **Panneau :**
  - ouvert par défaut à partir de 1280 px, en tiroir en dessous ;
  - todos, arbre de l'équipe, fichiers modifiés, carte du contexte (treemap, seuil de compaction) ;
  - worktree, journal, hôte, ticket.
- **Démarrage :**
  - une session lancée depuis la Vue ou depuis Nouvelle session s'ouvre sur sa demande ;
  - elle part dans `permissions.defaultMode` (§ 3.5) ; en mode plan, le plan s'affiche pour approbation avant
    l'exécution ;
  - en Équilibré, ses questions de cadrage partent dans T'attend (quand l'autonomie existe, § 3.5).
- **Touches** (décidé le 2026-12-03, mêmes lettres que le TUI) :
  - hors du champ de saisie : `o` ouvre le récit en mode inspection (Ctrl-O du TUI), `t` le plan et l'équipe
    (Ctrl-T), Échap Échap le rewind ;
  - dans l'inspection : j/k, `[` `]` (tours), n/N (échecs), Entrée (replier ou déplier), `e` (fichier à sa ligne
    dans Code), `y` (copier), `r` (relancer le prompt du tour), `d` (revue du tour) ;
  - la file stricte passe par Alt-Entrée et par le bouton « Mettre en file » ;
  - une barre d'aide en pied liste les touches du contexte.

### 5.7 Nouvelle session

- Page centrée façon accueil de chat : « Bonsoir. On attaque quoi ? ».
- Le **même composant de saisie** que la Vue, déplié.
- **Pastilles :** Projet, Objectif, Mode (modes du core, `permissions.defaultMode` par défaut), Compte
  (auto = Router). La pastille Autonomie (défaut du projet, dérogeable pour la session) revient avec l'inbox et le
  moteur (§ 3.5).
- **Menu « plus » :**
  - modèle et effort ;
  - « Arrêter au-delà de » (budget de la session et de ses sous-agents, en dollars au prix catalogue : budget hérité
    de `budget` de tmrw.jsonc, 5 $, 20 $ ou sans limite ; conclusion sans outils à 100 %, arrêt à 120 %, part du
    budget dans l'en-tête de la session dès 50 %) ;
  - worktree neuf ou branche courante ;
  - quand : maintenant, cette nuit ou après la session en cours du ticket.
- **Ligne « ce qui va se passer » :** elle dit le mode de départ, puis, quand l'autonomie existe, si son niveau
  est hérité ou propre à la session. Si le plafond est atteint : « elle démarre dès qu'une place se libère ».
- **Départs suggérés :** reprendre une session en pause, ticket en file, échec récent. Un clic remplit
  le champ sans lancer.
- La page est gardée malgré la saisie de la Vue : c'est le point d'entrée « Lancer » sur téléphone, et
  l'endroit des réglages fins.

### 5.8 Code (espace projet)

Un outil plein écran, pas une page à lire. Il n'existe que dans un projet.

- **Trois zones façon IDE :**
  - à gauche, Fichiers (statut git, point si une session modifie le fichier), Recherche (⌃⇧F) et Git
    (message de commit rédigé par un agent, commit avec annulation, worktrees des sessions) ;
  - au centre, des onglets en deux groupes au plus (⌃\ découpe) : fichier, terminal, diff, session ;
  - à droite, le panneau projet : sessions, objectifs, skills et agents du dépôt (un clic lance une
    session), dépôt, synthèse des réglages.
- **Éditeur léger :**
  - coloration, numéros de ligne, Ctrl-S ; pas de LSP ;
  - si une session modifie le fichier ouvert, un bandeau le dit, avec « voir sa version » qui ouvre le
    diff.
- **Terminaux persistants** servis par le daemon : Claude Code, Codex, tmrw, shell.
  - Fermer l'onglet masque le terminal sans l'arrêter.
  - Un terminal peut être rattaché à une session ; « détacher » le libère sans arrêter la session.
- **Sélecteur de worktree :** la copie de travail par défaut, les worktrees des sessions en lecture
  seule.
- **Raccourcis :** ⌃P ouvre un fichier, ⌃` ouvre un shell.
- **Barre d'état :** branche, hôte, agents, terminaux, position.
- **Téléphone :** l'éditeur reste en plein écran, l'arbre et le panneau passent en tiroirs.

### 5.9 Pull requests

- **Groupes :**
  - Prêtes à fusionner (tout est vert, la fusion revient à l'humain) ;
  - Attendent ta relecture (projet en Prudent) ;
  - Bloquées, avec le diagnostic de l'agent et « Relancer l'agent sur l'échec » ;
  - En cours (brouillons des sessions).
- **Ligne :** les contrôles en pastilles (CI, clippy/fmt, garde de perf, revue ADR), le diff +/−,
  l'auteur et le ticket.
- **Fusion :** quand la fusion des PR vertes est accordée (confiance gagnée), un bandeau le rappelle avec
  « Régler ».
- **Projet sans GitHub :** état vide expliqué (« livraisons en branches locales »).

### 5.10 Livraison

La page répond à : puis-je fusionner sans relire ligne à ligne ?

- **Bandeau de décision** en haut, avant les preuves : « Fusionner », « Renvoyer… ». « Renvoyer… » ouvre un champ de
  consigne, comme « non » dans une permission ; la consigne repart à l'agent, même session et même worktree.
- **Ce qui a changé :** en langage clair, 3 puces.
- **Ce qui est prouvé :**
  - tests ;
  - clippy et fmt ;
  - garde de perf, ouverte par défaut, avec un tableau base / maintenant / écart / cible ;
  - revue ADR 0017.
- **Fichiers :** le diff de chaque fichier.
- **Coût et temps.**
- **Déroulé :** les jalons de la session, avec les relances en rouge.

### 5.11 Extensions

La page répond à : qu'est-ce qui est actif ici, d'où ça vient, est-ce que ça sert ?

- **Sections :** Skills (`/`), Agents (`@`), Serveurs MCP, Hooks, Instructions (CLAUDE.md, règles).
- **Ligne :** source (`~/.claude`, plugin, `.claude/` du dépôt avec l'étiquette « dépôt »), usage sur
  7 j, interrupteur par projet avec annulation.
- **Suggestions** tirées des sessions, par exemple « tes sessions lancent clippy puis fmt après presque
  chaque modification : en faire un hook PostToolUse ».
- **Vue globale :** le profil utilisateur.

### 5.12 Capacité

La page répond à : que peuvent encore porter mes comptes, et vais-je saturer cette semaine ? Elle est
toujours globale.

- **Alerte de bascule** imminente, avec « Basculer maintenant ».
- **Phrase de prévision**, par exemple « elle finit à 78 % et perso sera plein jeudi ».
- **Une carte par compte :**
  - fenêtres 5 h et 7 j avec leur heure de réinitialisation, et la fin de semaine prévue ;
  - ou bien la dépense du mois sur le budget, ou bien les requêtes du jour ;
  - un histogramme sur 7 jours ;
  - seuils : chaud à 85 %, plein à 95 %.
- **Part de capacité par projet et par objectif**, sur 7 jours.
- **Sur 30 jours :** la charge par jour empilée par projet, et le taux de hit du cache (cible 85 %).
- **Sessions les plus gourmandes.**

### 5.13 Journal

La page répond à : ce qui a été fait, par qui et à quel coût. Elle a deux onglets.

- **Bilan :**
  - période jour, semaine (défaut) ou mois, comparée à la précédente ;
  - une phrase de bilan ;
  - 4 indicateurs : livré, temps d'agent, ton temps (en baisse = mieux), capacité ;
  - la répartition par projet, le livré, et « ce qui a coincé » ;
  - export en Markdown (copié) et envoi sur un canal.
- **Sessions :** une recherche plein texte dans les intentions, les bilans et le journal complet, avec
  des extraits d'événements. Filtres par état et par dépôt. « Reprendre » une session abandonnée.

### 5.14 Réglages

- Une seule page pour tout :
  - recherche (`/`) ;
  - sélecteur de portée (§ 3.9) ;
  - navigation par sections, avec le nombre de valeurs modifiées à la portée choisie ;
  - bascule Formulaire / Fichier.
- **Sections :**
  - Général ;
  - Autonomie ;
  - Agents et parallélisme ;
  - Modèles et Router (shadow, monter de modèle sur échec) ;
  - Comptes et bascule ;
  - Pilote automatique ;
  - Permissions et sécurité (juge, bac à sable, domaines, secrets, règles allow et deny avec leur portée
    « hérité de » / « modifié ici ») ;
  - Extensions ;
  - Tickets et objectifs (source, définition d'un objectif, preuve de livraison, fenêtre de rythme) ;
  - Notifications (canaux, heures calmes, résumé périodique) ;
  - Contexte et mémoire ;
  - Apparence ;
  - Avancé.
- Certains réglages n'existent qu'à une portée : workspace, thème, port, plafond global.
- Le web lit tout et permet les petites éditions : activer une extension, un hook, une règle, changer
  un modèle par défaut.

### 5.15 Système

La page répond à : quelles machines font tourner les agents, ce qui y accède, ce qui s'y décide. Elle est
toujours globale.

- **Hôtes :**
  - processeur, mémoire, disque, places d'agents, version (mise à jour disponible) ;
  - nettoyage des worktrees de sessions fusionnées ;
  - un hôte hors ligne garde ses sessions en pause, sans rien perdre ;
  - ajout par `tmrw remote add <hôte>` (SSH ; aucun code à saisir).
  - **routage** (décision « Projets, groupes et hôtes ») : une nouvelle session part sur l'hôte choisi, sinon
    l'hôte préféré du projet ou de son groupe s'il est en ligne et a de la place, sinon l'hôte en ligne qui a
    le plus de places libres, le poste d'abord ; les places libres d'un hôte sont son propre plafond
    (`maxConcurrent`, publié dans son état) moins ses sessions en cours ; la route et les places sont
    montrées et modifiables avant le départ (Nouvelle session, `tmrw --host <hôte>`, `tmrw --bg`) ;
  - **copie par hôte** : un projet garde une copie par hôte, au même chemin relatif au workspace ; une session
    qui part sur un hôte sans copie la crée (clone du remote GitHub, sinon bundle poussé par SSH) ;
  - **sessions distantes** : la Vue et Sessions les listent avec leur hôte ; leur page de revue montre le diff
    que le daemon de l'hôte donne (`session.diff`), sans rien récupérer ; à la fin d'un tour avec de nouveaux
    commits, ou quand la livraison est demandée, le poste fait revenir la branche (`session.return` : poussée
    au remote par l'hôte, sinon récupérée par SSH), une seule fois par tête ;
  - **comptes délégués** : le poste garde seul le jeton de renouvellement ; à chaque passage sur un hôte il
    pousse un jeton d'accès frais dès qu'il reste moins d'un quart de sa durée de vie à celui de l'hôte, et dès
    que l'hôte revient en ligne ; coupé du poste, l'hôte vit sur son jeton en cours ; les clés API se copient
    telles quelles.
- **Appareils** (authentification décidée le 2026-12-03) :
  - `tmrw web` ouvre `http://127.0.0.1:<port>/pair#<code>` : lien d'appairage à usage unique, valable 5 min ;
  - le téléphone suit le même chemin par QR code (`tmrw web pair` dans le terminal, ou ici) ;
  - le code s'échange contre un jeton d'appareil de 256 bits posé en cookie `HttpOnly`, `SameSite=Strict`,
    `Secure` hors localhost ; le même cookie sert pour fetch, SSE et WebSocket, toujours avec vérification
    d'`Origin` et de `Host` (localhost, 127.0.0.1, plus `web.allowedHosts`), sans CORS ; 401 sinon, et le front
    montre la page d'appairage ;
  - le daemon ne garde que le haché du jeton (SHA-256), avec nom, type d'appareil, date d'ajout et dernier usage,
    en 0600 dans `~/.local/share/tmrw/devices.json` ;
  - un script reçoit son jeton de `tmrw web pair --token <nom>` (affiché une fois, `Authorization: Bearer` sur
    `/api/v1`, 401 sinon) ; `tmrw web devices` et `tmrw web revoke <nom>` le listent et le révoquent, la liste
    d'appareils le montre avec l'icône « code » ;
  - pas d'expiration : l'appareil vit jusqu'à sa révocation, possible pour tout appareil sauf le courant ; elle
    coupe ses flux ouverts.
- **Maintenance :**
  - mise à jour au repos, sans couper les terminaux ;
  - sauvegarde nocturne du journal, vérifiée ;
  - rétention ;
  - diagnostic anonymisé, sans secrets.
- **Journal de sécurité :** refus et blocages, accords (humain, juge, règle), secrets masqués, contenu
  non fiable. Équivalent de `tmrw audit`.

## 6. Composants transverses

### 6.1 Saisie unique

Le même composant sert dans la Vue, dans Nouvelle session et dans la session.

- **Saisie :**
  - Entrée envoie, Maj-Entrée passe à la ligne ;
  - le champ grandit jusqu'à 240 px ;
  - texte en 16 px sur téléphone, pour éviter le zoom d'iOS.
- **Pastilles dans le champ**, cochées selon le contexte. Un menu « … » donne les options fines.
- **Mentions et commandes :** `@` pour les agents, fichiers et symboles ; `/` pour les skills et les
  commandes. Les deux sont filtrés par contexte.
- **Pièces jointes :** bouton, glisser-déposer ou collage. La dictée vocale est aussi possible.
- **Mode replié** (Vue) :
  - une ligne avec un chevron et l'indice `/` ;
  - au focus, le texte ne bouge pas et la barre d'outils apparaît dessous ;
  - le champ se replie s'il est vide.
- **Un seul champ pour tout :** question, commande ou travail. tmrw tranche :
  - une question ou une commande reconnue (« où en est la tranche 2 », « pause perso », « qu'est-ce qui
    a coûté le plus ») reçoit une réponse sur place, dans une carte avec ses actions ;
  - tout le reste lance une session ;
  - une ligne sous le champ annonce ce qui va se passer : « ↵ tmrw répond ici, rien n'est lancé » ou
    « ↵ lance une session sur X · niveau · compte ».
- **Projet en vue globale :**
  - il est déduit du texte et la pastille indique « · déduit » ;
  - sinon tmrw demande « Sur quel projet ? » ;
  - « Tout le workspace » lance sur le dossier racine, pour les actions qui touchent tous les projets.

### 6.2 Annulation et retours

- **Toast :** centré en bas, avec une jauge de temps et « Annuler » (5-6 s).
- Une décision tranchée sort de la liste mais reste annulable pendant ce délai.
- « Plus tard » reporte une décision au lendemain 9:00.

### 6.3 États

Chaque page prévoit cinq états :

- **chargement :** squelettes, sans animation si `prefers-reduced-motion` ;
- **vide :** une explication et 1 ou 2 actions ;
- **erreur du daemon :** bandeau, données conservées, « Réessayer » ;
- **hors ligne :** bandeau, dernier état grisé, actions désactivées, reconnexion automatique ;
- **charge extrême :** 50 sessions, 36 décisions, 30 jours d'historique.

Une page dont la donnée vient d'un autre chantier montre son état vide, avec une ligne qui nomme ce qui
l'activera (décidé le 2026-12-03) : `tmrw-web` ne sert que ce que le core et le journal savent.

Dans les maquettes, ces états se simulent par `?etat=chargement|vide|erreur|hors-ligne|charge` ou depuis
la palette.

### 6.4 Notifications

- Onglet ouvert (titre, favicon) et canaux (ntfy, e-mail). Aucun service push tiers.
- Une décision est notifiée tout de suite, groupée toutes les 15 min, ou jamais.
- Heures calmes : 22:00 → 08:00.
- Résumé périodique envoyé sur un canal.

## 7. Système visuel

- **Direction :** « Instrument ». Dense et précise, neutres zinc, bordures de 1 px, coins de 6 px, pas
  d'ombre sur les cartes. Pour le web, elle remplace la palette ANSI, qui reste celle du TUI.
- **Accent :** noir et blanc. Il marque ce qui attend l'humain et l'action principale. Pas de couleur de
  marque.
- **Signaux :** une couleur seulement quand elle informe.
  - vert (`#4ade80`) : livré, dans les temps ;
  - ambre (`#fbbf24`) : risque, quota ≥ 85 % ;
  - rouge (`#f87171`) : échec, bloqué, irréversible ;
  - sarcelle (`#2dd4bf`) : agents au travail ;
  - chaque signal a un fond à 9 %.
- **Une couleur par projet :** rose, orange, bleu, sur une pastille carrée de 8 px.
- **États de session :**
  - attend toi : point plein avec un halo, titre en gras ;
  - au travail : point sarcelle qui pulse ;
  - en file : cercle creux ;
  - pause : deux barres ;
  - livré : ✓ vert ;
  - échec : ✕ rouge.
- **Pas de barre ni de bordure colorée sur le côté** pour signaler un état ou une sélection. On utilise
  une teinte de fond ou la couleur de l'icône.
- **Visualisation de données :** niveaux de gris et motifs (hachures pour les prévisions). Le vert,
  l'ambre et le rouge ne servent qu'aux seuils.
- **Typographie :**
  - Inter 400/500/600 pour le texte ;
  - JetBrains Mono 400/500 pour les chiffres (tabulaires), le code et les chemins ;
  - les deux en woff2 embarqués (OFL) ;
  - tailles : 13,5 px pour le texte, 15 px sur téléphone.
- **Icônes :** sous-ensemble Lucide inline (ISC).
- **Densité :** lignes de 34 px sur desktop. Sous 640 px : lignes de 48 px, cibles de 40 à 44 px,
  safe-area.
- **Thèmes :** système (défaut), sombre, clair, contraste élevé.
- **Mouvement :**
  - discret et utile : transitions de 150 ms, texte qui s'écrit, compteurs, pouls des agents ;
  - tout est coupé par `prefers-reduced-motion`.
- **Logo :** « Horizon ». Un « t » dont la barre est l'horizon, avec un soleil qui se lève. Le soleil
  passe en sarcelle et monte quand un agent travaille (menu, rail, favicon).

## 8. Téléphone

Le parcours type : une notification, ouvrir la Vue, trancher, éventuellement relancer un travail.

- La Vue d'abord. Les lignes de T'attend deviennent entièrement cliquables vers le tiroir plein écran.
- « Lancer » au centre de la barre d'onglets.
- Les autres pages passent par la feuille « Plus » (§ 4.3).
- Installable en PWA (§ 1) ; badge d'icône = nombre de décisions en attente.
- L'appairage se fait par QR code depuis Système.

## 9. Hors périmètre (pour l'instant)

- Serveur, SSE réel, i18n EN : les maquettes sont en FR avec des données factices.
- Coque desktop (tranche 7).
- LSP et éditeur complet : l'espace projet reste léger.
- Réécriture des prompts par un LLM avant envoi.
- tmrw comme tracker : pas de création ni de découpage imposé de tickets.

## 10. Écarts connus entre maquettes et spec

À corriger dans les maquettes. Chaque correction retire sa ligne.

- **Libellés hérités :**
  - « Aujourd'hui » au lieu de « Vue » :
    - le titre d'onglet en vue projet (`index.html:299`) ;
    - « Revient à Aujourd'hui » (`index.html:317`) ;
    - `projet.html:496`.
  - « Cockpit » : `session.html:99`, `livraison.html:157`.
  - « Inbox » :
    - `livraison.html:42` et `:161` ;
    - `session.html:532-533`, qui doit dire « T'attend ».
- **Autonomie :** `data.js` utilise encore Direct et Autonome encadré. L'affichage doit être partout
  Prudent, Équilibré, Autonome.
- **Bascule de compte :** le seuil vaut 90 % dans l'alerte de Capacité (`comptes.html:63`) et 85 % dans
  Réglages. 85 % fait foi.
- **Portées des réglages :** la maquette n'offre que Global → projet → objectif. Les portées hôte et
  session manquent.
- **« Modifier les règles »** (`reglages.html:209`) pointe vers Système, qui n'a pas d'éditeur de
  règles.
- **Vue :**
  - les indicateurs ne se filtrent pas par projet ;
  - l'aperçu « ce qui va se passer » (`isCmd`) ne couvre pas toutes les intentions auxquelles tmrw
    répond sur place ;
  - les suggestions de la vue projet sont celles de tomorrow-code, quel que soit le projet ;
  - « Plus tard » dans le tiroir ne retire pas la décision.
- **Objectifs :** un clic sur l'interrupteur d'un objectif en mode `nuit` le passe en `auto` et perd le
  créneau.
- **Journal :** l'onglet Sessions ignore le projet courant ; « Journal du projet » n'ajoute pas `?p=`.
- **Nouvelle session :**
  - les plafonds sont en dur (`PAR`) au lieu de venir de l'enveloppe ;
  - la grille de départs en vue globale montre 3 cartes au lieu de 4.
- **Démarrage de session :** le chemin est le même pour les trois niveaux d'autonomie. Le plan éditable
  n'apparaît que sans niveau.
- **Valeurs en dur :**
  - compteurs Tickets et Code du menu ;
  - panneau projet (« PR #93 · CI verte », synthèse des réglages) ;
  - `livraison.html` montre toujours la PR #93.
- **Dates :** le 29 nov. est un dimanche, pas un samedi (`historique.html:160`, `index.html:305`).

## 11. Questions ouvertes

Aucune. Les choix du 2026-11-30 (feuille « Plus », règles de permission, « Renvoyer… », planches archivées) sont dans
les sections concernées et dans `docs/internal/decisions.md`.

## 12. Renversements

Choix faits puis remplacés, pour ne pas les rouvrir sans raison. Le détail est dans `docs/internal/decisions.md`.

| Sujet | D'abord | Puis | Aujourd'hui | Pourquoi |
|---|---|---|---|---|
| Accent | ambre unique | indigo | noir et blanc + signaux | la couleur seulement quand elle informe |
| Accueil | cockpit + inbox séparés | « Aujourd'hui » (attention d'abord) | « Vue » avec période | une seule entrée, la période sans changer de page |
| Cockpit | colonnes | liste groupée, puis frise-liste | Travail par objectif | tenir 50 sessions, identique sur téléphone |
| Menu | 6 entrées | 3 groupes, puis 4 entrées + Système | même squelette par contexte (§ 4.2) | plus de pages, contexte global ou projet |
| Hôte | sélecteur d'hôte | — | sélecteur de contexte (projets par hôte) | on pense en projets, pas en machines |
| Tickets | registre tmrw + lien GitHub | — | là où vit le projet | ne pas devenir un tracker |
| Gabarit | largeurs par page | deux largeurs à gauche | deux largeurs centrées | le contenu ne saute plus d'une page à l'autre |
| Autonomie | formulaire d'enveloppe | — | confiance gagnée, formulaire en Réglages | aucun réglage préalable à faire |
| Saisie de la Vue | barre d'intention à part | — | composant de Nouvelle session replié | un seul composant, mêmes pastilles |
| Logo | logotype « tmrw » mono + curseur | — | Horizon | vivant (agents au travail) et lisible à 16 px |
| Rôle du web | cockpit de supervision, pas un second client | — | couvre tout le TUI (2026-12-02) | une seule surface suffit pour tout faire, téléphone compris |

## 13. Construction (décidée le 2026-11-30)

Le front avance en parallèle du core, sur un contrat figé et un faux serveur ; le branchement au daemon réel
se fait en tranche 4 sans refaire les écrans. Les maquettes sont réécrites en composants Solid (jetons de
`style.css` repris), page par page, et les écarts du § 10 se corrigent au portage. Les planches de choix
sont dans `web/mockups/archive/`.

- **W0, contrat et outillage :** types `ts-rs` des événements et commandes de la Vue, `web/app/` (Vite, Solid,
  TypeScript), faux serveur SSE et POST, `pnpm dev|build|check`, feature `web`.
- **W1, squelette :** routeur (`?p=`), menu, rail, barre mobile, feuille Plus, sélecteur de contexte,
  palette, thèmes, cinq états, toasts d'annulation, raccourcis, PWA, budgets et banc front.
- **W2, Vue :** saisie unique, indicateurs, T'attend (virtualisé), tiroir de décision, Travail, Comptes, Fil.
- **Ensuite :** Sessions, Session, Objectifs, Objectif, Tickets, Capacité, Journal, Pull requests,
  Livraison, Réglages, Système, Extensions, Code (après le daemon).

### Conventions de construction (cadrées le 2026-11-30)

- **Contrat :** crate `tmrw-web-types`, projection propre au web (décisions, objectifs, comptes, sessions),
  que le daemon alimentera depuis les `Event` du core. Types TS générés par `ts-rs` et committés : le front
  n'exige pas cargo.
- **Protocole :** `GET /api/snapshot?p=…` renvoie l'état de la page et un `seq` ; `SSE /api/events?since=seq` envoie des
  deltas JSON compacts `{seq, topic, op}`, un flux par client, filtré par contexte côté serveur. Coupure ou
  onglet caché : reprise par `Last-Event-ID`, sinon nouvel instantané.
- **Faux serveur :** Node/TS dans `web/app/dev`, données reprises de `data.js`, scénarios rejouables (50
  sessions, 36 décisions, hors ligne, erreur, latence et coupures injectées). Gardé comme banc d'essai (décidé le
  2026-12-03) : il sert `pnpm dev`, `pnpm e2e:load` et `pnpm bench`, n'est jamais servi par le binaire, et suit le
  contrat généré, qui casse le typage s'il diverge. Le binaire sert `tmrw-web`, avec les seules données réelles.
- **Outillage :** pnpm, Biome (lint et format), Vitest, `scripts/budget.ts`. Pas de Playwright : tests e2e et
  latences avec Obscura (CDP). Spike W0 (Obscura 0.2.7) : il exécute l'app Solid, les flux SSE, le proxy Vite,
  la mise en page (`getBoundingClientRect`), les styles calculés et les captures. Il ne fournit ni entrées
  `paint` (pas de FCP ni de LCP), ni `PerformanceObserver` au-delà de `mark` et `measure`, et son
  `performance.memory` compte tout l'isolat V8 (≈ 51 Mo pour 1,5 Mo de tas réel). LCP, tas et installation
  PWA restent donc sur Chromium via chrome-devtools. Pistes d'issues amont : entrées `paint`, types
  `PerformanceObserver`, `performance.memory`.
- **i18n :** dès W1, fonction `t()` typée sur les clés (≈ 1 Ko), catalogues FR et EN chargés par langue.
- **Code :** CSS écrit à la main, jetons de `style.css`, CSS critique inline et le reste par route ; état par
  signaux et stores Solid, sans bibliothèque d'état.
- **Livraison :** une PR par lot (W0, W1, W2), job CI séparé filtré sur `web/**` (`pnpm check`,
  e2e) ; `bench/perf.sh` Rust inchangé. Les maquettes, la spec et les décisions partent d'abord dans une PR docs.
- **Fidélité aux maquettes :** comparaison visuelle manuelle en fin de lot (subagent `browser`), à 1440, 1024
  et 390 px, dans les deux thèmes. Pas de tests de capture.

### État de W1 (2026-11-30)

- **Fait :** routeur (`?p=`, liens interceptés), menu 224 px, rail 60 px, barre d'onglets et feuille « Plus »,
  sélecteur de contexte, palette `Ctrl-K`, raccourcis `g` + lettre, `n`, thèmes (système, sombre, clair,
  contraste), états chargement / vide / erreur / hors ligne (`?etat=`), toasts d'annulation, i18n EN/FR,
  PWA (manifest, icônes, service worker), titre, badge d'icône et favicon vivants, polices réduites aux glyphes
  utilisés (Inter ≈ 16 Ko, JetBrains Mono ≈ 9 Ko). Les pages sont des gabarits (titre et question de la page).
- **Banc front** (`pnpm bench`, base dans `bench/baseline/web.json`) : build servi par `vite preview`, faux daemon en
  charge, Chrome headless, médiane de 5 chargements à chaud. Un Chrome neuf retarde sa première image d'environ
  300 ms, sans rapport avec l'app : le premier chargement sert d'échauffement. Mesuré : JS 17,5 Ko et CSS 3,6 Ko
  (brotli), FCP 144 ms, LCP 176 ms, tas 1,1 Mo, 165 nœuds DOM, aucune tâche longue. Cibles : § 1 ; base : +5 %
  maximum sur taille, tas et nœuds.
- **Contraintes pour `tmrw-web` :** servir `index.html` pour tout chemin inconnu (routage côté client) et vider les
  en-têtes du flux SSE dès l'ouverture (un commentaire `: open`), sinon `onopen` ne se déclenche pas.
- **Reste hors de W1 :** e2e Obscura et banc dans la CI (installation d'Obscura à fiabiliser), ouverture de la modale
  « Nouveau projet », terminaux et éditeur.

### État de W2 (2026-11-30)

- **Fidélité :** les maquettes font foi. Le CSS de `style.css` et celui de la Vue sont repris tels quels et le DOM
  reproduit les classes des maquettes ; comparaison à 1440 px et 390 px, thèmes clair et sombre.
- **Fait :** la Vue (période, pilote auto, saisie unique avec pastilles, suggestions et carte de réponse,
  indicateurs avec sparklines, T'attend avec lots, tiroir par type, barre d'actions groupées, Travail avec couloirs
  de 2 h, Comptes, Fil), coque identique aux maquettes (rail, projets avec compteurs et étiquettes, palette,
  toast unique avec jauge), « Renvoyer… » avec consigne (§ 5.10).

### État de W4 (2026-11-30)

- **Fait :** Objectifs (cartes avec progression, prévision hachurée et raison en une ligne, interrupteur de pilote ; calendrier
  avec un couloir par objectif et la capacité des comptes par jour ; infobulles) et Objectif (phrase de synthèse chiffrée,
  leviers, rythme sur 14 jours, tickets par statut, règles « hérité de » / « modifié ici » avec « Appris », fil).
  `GET /api/objective?id=` porte le détail ; la liste vient de l'instantané.
- **Sources de tickets (§ 3.3 à 3.5) :** `Project.ticket_source` et `backlog_file` ; un projet sans source affiche un état vide
  qui propose de lire le backlog, d'en créer un ou de connecter GitHub ou Linear (`ConnectSource`). La vue globale agrège les
  projets qui ont une source et signale les autres.
- **Chaînes par page :** le français et l'anglais d'une page vivent dans `pages/*/strings.ts` et arrivent avec elle ; le noyau
  ne garde que la coque et la Vue. Le premier écran ne porte plus le texte des autres pages (JS initial 36,6 Ko).
- **Disque :** la machine de dev était pleine à 100 % pendant ce lot (des dossiers `/tmp/atd-*` de 2 à 3 Go) : le banc
  et `cargo` échouent dans ce cas.

### État de W5 (2026-11-30) : charge et chargement paresseux

- **Charge :** le scénario du banc passe à 145 décisions et 120 sessions. À ce volume la Vue affiche 7 décisions, 4 objectifs et
  3 sessions par objectif étendu, soit environ 750 nœuds et 1 500 px à 1440 × 900.
- **Chargement paresseux :** un bloc sous la ligne de flottaison n'est construit qu'à l'approche de l'écran (`Lazy`, à 400 px) :
  Travail, Comptes et Fil sur la Vue, les groupes de Sessions au-delà des deux premiers, Tickets, Règles et Fil d'un objectif, les
  anciens tours d'une session. Les lignes de Sessions et les cartes d'Objectifs utilisent `content-visibility: auto`. Une page
  de Sessions montre 25 lignes par groupe, puis « Afficher n de plus ». Au premier rendu sous cette charge : 343 nœuds, 1,2 Mo de tas.
- **Garde-fou :** `pnpm e2e:load` rejoue le parcours avec ce volume et échoue si T'attend dépasse 7 lignes, Travail 4 objectifs ou
  6 sessions, ou la Vue 1 200 nœuds ; `pnpm bench` mesure le même scénario.
- **Menu de contexte :** réparé (les entrées n'avaient pas l'attribut `data-proj` que le CSS attend) et fermé par un clic ailleurs.
  Le banc sert sur le port 5197 : le 5198 reste à l'app de dev.

### État de W6 (2026-11-30)

- **Fait :** Tickets (sources et synchronisation, filtres, groupes à 25 lignes puis « Afficher n de plus », « Confier à un agent »),
  Capacité (alerte de bascule à 85 %, une carte par compte avec fenêtres et histogramme, part par projet, charge et taux de hit
  sur 30 jours avec infobulles, sessions les plus gourmandes) et Journal (Bilan par jour, semaine ou mois avec comparaison, export
  Markdown ; Sessions avec recherche plein texte côté daemon, filtres et reprise).
- **Routes :** `GET /api/tickets`, `GET /api/capacity`, `GET /api/bilan?period=`, `GET /api/history?q=&state=&repo=`.
- **Écarts voulus :** les durées de réinitialisation sont calculées (« 0 h 41 »), la phrase de dérive du Bilan vient des données et
  le seuil de bascule affiché est 85 % (la maquette disait 90 %, cf. § 10).

### État de W7 (2026-11-30)

- **Fait :** Pull requests (groupes prêtes, relecture, bloquées, en cours ; contrôles en pastilles ; bandeau de fusion accordée),
  Livraison (bandeau de décision, ce qui a changé, preuves dépliables dont le tableau de la garde de perf, fichiers, coût et
  déroulé) et Extensions (skills, agents, MCP, hooks, instructions par contexte, interrupteur par projet avec annulation,
  suggestion de hook).
- **Routes :** `GET /api/prs`, `GET /api/delivery?pr=`, `GET /api/extensions?p=`.
- **Interrupteur :** `.sw-btn` et `.sw` passent dans le CSS commun.

### État de W8 (2026-11-30)

- **Fait :** Réglages (schéma typé servi par le daemon, portée global → projet → objectif, « hérité de » / « modifié ici · rétablir »,
  recherche, vue Fichier en TOML, contrôles : interrupteur, choix, nombre avec « auto », curseur, étiquettes, ordre des comptes,
  extensions ; règles allow/deny dans Permissions et sécurité) et Système (hôtes et ressources, appareils et appairage par QR,
  maintenance, journal de sécurité filtrable).
- **Autonomie et sources de tickets (§ 3.4, 3.5) :** pour un projet sans source, la section Pilote automatique et l'enveloppe par
  objectif n'apparaissent pas ; Autonomie reste réglable, avec une ligne d'explication et « Connecter ».
- **Routes :** `GET /api/settings?scope=`, `GET /api/system`, `GET /api/pairing` ; commandes `SetSetting`, `ResetSetting`,
  `RevokeDevice`, `ForgetHost`, `JoinHost`, `CleanWorktrees`, `RunMaintenance`.
- **À brancher avec le daemon :** le QR d'appairage est dessiné par le daemon (`Pairing.qr_svg`) ; le faux serveur renvoie un motif
  de substitution. Le schéma des réglages vivra dans `tmrw-config` (backlog, lot 5) ; celui du faux serveur en est la copie des maquettes.

### État de W9 (2026-11-30)

- **Fait :** Nouvelle session (« Bonjour. On attaque quoi ? », saisie dépliée avec les mêmes pastilles que la Vue plus effort, budget,
  worktree et quand, ligne « ce qui va se passer » qui dit si le plafond est atteint, départs suggérés qui remplissent le champ sans
  lancer). La saisie est le composant de la Vue (`Composer`, variante `new`) : un seul composant, comme décidé.
- **Contrat :** `StartSession(NewSession)` renvoie `Reply::Started` ; `GET /api/starters?p=` fournit les départs.
- **Chargement :** le tiroir de décision et la palette ne se chargent qu'à l'ouverture (JS initial 38 Ko avec la saisie complète).

### État de W10 (2026-11-30)

- **Fait :** Code. Arbre paresseux (un dossier se lit à l'ouverture, état d'ouverture mémorisé), Recherche (⌃⇧F, résultats groupés,
  clic = ouvre à la ligne), Git (modifications, worktrees des sessions, commit), éditeur CodeMirror 6, onglets en deux groupes
  (⌃\ découpe), terminaux xterm.js sur WebSocket `/api/terminal`, diff et récit de session en onglets, ouverture rapide (⌃P),
  panneau projet (skills et agents lancent une session préremplie : `/nouvelle?q=`), barre d'état. Rail compact forcé.
- **Chargement :** l'éditeur (≈ 100 Ko gzip) et xterm (≈ 84 Ko gzip) sont deux chunks ; la grammaire du fichier ouvert en est un
  troisième ; rien de cela n'est chargé hors de Code. JS initial 38,4 Ko.
- **Contrat :** `GET /api/tree?dir=`, `/api/file?path=`, `/api/files`, `/api/search?q=`, `/api/git?p=`, commandes `SaveFile` et
  `Commit`, WebSocket `/api/terminal?id=&program=&p=` (flux brut vers le PTY, `\0resize:cols,rows` pour la taille).
  Un terminal fermé reste dans le menu Terminal tant que la page vit ; le daemon, lui, ne l'arrête pas.
- **Écarts avec la maquette, à lever avec le daemon :**
  - le sélecteur de worktree n'affiche que la copie de travail (l'API de l'arbre ne prend pas encore de worktree) ;
  - « Rédiger » (message de commit par un agent) et « détacher » (terminal d'une session) attendent leurs commandes ;
  - le faux serveur ouvre un shell local par connexion et ignore le redimensionnement ; les terminaux d'agents y sont des shells ;
  - la recherche est une sous-chaîne, sans regex ni filtres.

### État de W11 (2026-11-30)

- **Fait :** Bienvenue (4 étapes, identique à la maquette : compte et habitudes repris, dépôts trouvés ajoutables d'un clic, « Autre… »),
  fenêtre « Nouveau projet » (nouveau dossier, dossier existant avec ce que le daemon y détecte, clonage ; hôte au choix) ouverte depuis
  le menu, le sélecteur de contexte et Bienvenue, états vides d'Objectifs, Capacité et Journal (une explication, une action).
- **Contrat :** `GET /api/welcome` (`Welcome`), `GET /api/discover?host=` (`Discovery`), commande `AddProject(NewProject::{Create, Open, Clone})`
  qui répond par un `ProjectUpsert`. Les chaînes vivent dans l'espace de noms `onboarding`, chargé avec la page qui s'en sert.
- **Écarts :** l'état vide de Système (« un seul appareil ») reste à faire.

### État de W12 (2026-11-30)

- **Fait :** la saisie gagne l'autocomplétion `@` (agents, fichiers du projet) et `/` (skills, commandes), les pièces jointes réelles
  (bouton, glisser-déposer, collage, vignette des images, taille, retrait) et la dictée vocale.
- **Contrat :** `POST /api/upload?name=` (le fichier en corps) renvoie `{ id }` ; `StartSession.attachments` porte ces identifiants.
  Les suggestions lisent `/api/extensions?p=` et `/api/files?p=`.
- **Dictée :** l'API de reconnaissance du navigateur ; le bouton prévient quand elle n'existe pas. Chrome l'envoie à un service de
  Google : à signaler dans Réglages quand le daemon proposera une dictée locale.
- **Chargement :** tout cela est un chunk (`assist`) chargé à la première utilisation ; le tiroir de pièces jointes, la barre d'écoute
  et la zone de dépôt aussi. Le bundler découpait solid-js en trois fichiers qui se compressent moins bien : un seul chunk
  `solid` (`vite.config.ts`). JS initial 39,7 Ko sur 40 : la marge est faible, le prochain ajout à la Vue doit être paresseux.

### État de W13 (2026-11-30)

- **Fait :** aperçu de fichier dans Session (feuille latérale en lecture seule, lignes touchées par la session marquées), ouvert depuis
  « Fichiers modifiés » et depuis « ouvrir le fichier » d'une étape ; état vide de Système (« un seul appareil ») ; `/code?file=` ouvre
  le fichier dans Code.
- **Contrat :** `GET /api/preview?path=` renvoie `FilePreview` (fenêtre du fichier, lignes touchées). Le faux serveur lit le diff git ;
  le daemon le calculera sur le worktree de la session.
- **Reste hors maquettes :** le branchement au daemon (tranche 4), les comptes réels dans Réglages, le banc front dans la CI.
