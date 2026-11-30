// Données factices partagées par les maquettes. Rien ici ne vient d'un vrai daemon.
window.TMRW_DATA = {
  hosts: [
    { id: "atlas", name: "atlas", detail: "cette machine", online: true },
    { id: "vps", name: "build-host", detail: "Tailscale · 34 ms", online: true },
    { id: "lab", name: "lab-arm", detail: "hors ligne depuis 2 j", online: false },
  ],

  accounts: [
    { id: "perso", name: "perso", provider: "Anthropic", logo: "claude", plan: "Max 20×", kind: "sub",
      w5: 87, w5reset: "0 h 41", w7: 58, w7reset: "3 j 6 h", equiv: "41,20 $", week: [22, 35, 18, 41, 29, 38, 41] },
    { id: "pro", name: "pro", provider: "Anthropic", logo: "claude", plan: "Max 5×", kind: "sub",
      w5: 23, w5reset: "3 h 12", w7: 31, w7reset: "5 j 2 h", equiv: "9,80 $", week: [8, 12, 4, 0, 15, 11, 10] },
    { id: "openai", name: "openai-api", provider: "OpenAI", logo: "openai", plan: "Clé API", kind: "api",
      spent: 18.4, budget: 50, today: "2,10 $", week: [1.2, 3.4, 0.8, 4.1, 2.6, 4.2, 2.1] },
    { id: "gemini", name: "gemini", provider: "Google", logo: "gemini", plan: "Gemini CLI · expérimental", kind: "daily",
      used: 312, limit: 1000, reset: "minuit", week: [120, 340, 80, 210, 0, 450, 312] },
  ],

  // Extensions découvertes dynamiquement : utilisateur (~/.claude), projet (.claude/ du dépôt), plugins.
  // scope : "user" | id de projet | "plugin:<nom>".
  extensions: {
    skills: [
      { name: "ship", scope: "user", desc: "Commits atomiques, push, PR vers dev" },
      { name: "pr", scope: "user", desc: "Push la branche et ouvre la PR" },
      { name: "land", scope: "user", desc: "Attend la CI et fusionne si verte" },
      { name: "commit", scope: "plugin:commit", desc: "Commit atomique, message conventionnel" },
      { name: "perf-guard", scope: "tomorrow-code", desc: "Lance bench/perf.sh et compare à la base" },
      { name: "adr-review", scope: "tomorrow-code", desc: "Confronte le diff à l'ADR 0017" },
      { name: "cerveau", scope: "sycode-v1", desc: "Seconde mémoire : stratégie, décisions, résultats" },
      { name: "studio-workflow", scope: "lowpoly-engine", desc: "Kanban, issue avant travail, PR liées" },
    ],
    agents: [
      { name: "haiku-exec", scope: "user", model: "haiku", desc: "Exécution répétitive : nettoyage git, vérifs" },
      { name: "sonnet-impl", scope: "user", model: "sonnet", desc: "Conflits de merge, implémentation avec jugement" },
      { name: "browser", scope: "user", model: "sonnet", desc: "Pilote Chrome au-delà de 3 appels" },
      { name: "adr-reviewer", scope: "tomorrow-code", model: "opus", desc: "Revue de conception avant PR" },
      { name: "rust-perf", scope: "tomorrow-code", model: "opus", desc: "Profilage et allocations" },
      { name: "stripe-check", scope: "sycode-v1", model: "sonnet", desc: "Vérifie montants en centimes et webhooks" },
    ],
    mcp: [
      { name: "github", scope: "user", tools: 38 }, { name: "chrome-devtools", scope: "user", tools: 26 },
      { name: "supabase", scope: "sycode-v1", tools: 21 }, { name: "stripe", scope: "sycode-v1", tools: 17 },
    ],
  },

  // Projet = dossier local, dépôt GitHub facultatif. color : p1..p3 (couleur d'identité).
  projects: [
    { id: "tomorrow-code", host: "atlas", path: "~/Workspace/tomorrow-code", github: true, repo: "sycatle/tomorrow-code", color: "p1", branch: "shared-history" },
    { id: "sycode-v1", host: "atlas", path: "~/Workspace/sycode-v1", github: true, repo: "sycatle/sycode-v1", color: "p2", branch: "main" },
    { id: "lowpoly-engine", host: "vps", path: "~/lowpoly-labs/engine", github: false, color: "p3", branch: "dev" },
  ],

  repos: [
    { id: "tomorrow-code", path: "~/Workspace/tomorrow-code", branch: "shared-history", dirty: 34 },
    { id: "sycode-v1", path: "~/Workspace/sycode-v1", branch: "main", dirty: 0 },
    { id: "lowpoly-engine", path: "~/Workspace/lowpoly-labs/engine", branch: "dev", dirty: 2 },
  ],

  // state : att (attend ta décision), run, wait (en file), pause, ok, bad
  sessions: [
    { id: "bench", title: "Banc de charge 50 sessions", repo: "tomorrow-code", branch: "perf/load-50", state: "att",
      status: "attend ta décision · permission", account: "perso", cost: "4 % de 5 h", dur: "38 min", ticket: "#62", obj: "perf" },
    { id: "router", title: "Router natif : choix du modèle par pas", repo: "tomorrow-code", branch: "feat/router", state: "att",
      status: "3 questions de cadrage", account: "pro", cost: "2 % de 5 h", dur: "6 min", ticket: "#71", obj: "t4" },
    { id: "isolation", title: "Isolation des sessions et journal en service", repo: "tomorrow-code", branch: "shared-history", state: "att",
      status: "livraison à valider · PR #93", account: "perso", cost: "11 % de 5 h", dur: "2 h 14", ticket: "#55", obj: "perf" },
    { id: "sse", title: "Corrige le parseur SSE Gemini", repo: "tomorrow-code", branch: "fix/gemini-sse", state: "run",
      status: "lance les tests de tmrw-provider", account: "perso", cost: "3 % de 5 h", dur: "12 min", team: 3, ticket: "#88", obj: "t2" },
    { id: "ctx", title: "Borne du contexte par session", repo: "tomorrow-code", branch: "feat/context-bound", state: "run",
      status: "lit crates/tmrw-context (14 fichiers)", account: "pro", cost: "1 % de 5 h", dur: "4 min", ticket: "#59", obj: "t2" },
    { id: "claudemd", title: "CLAUDE.md dans le préfixe de cache", repo: "tomorrow-code", branch: "feat/claude-md-prefix", state: "run",
      status: "écrit les tests d'intégration", account: "openai", cost: "0,64 $", dur: "21 min", ticket: "#79", obj: "t2" },
    { id: "hooks", title: "Hooks PreToolUse (délégué à Codex)", repo: "tomorrow-code", branch: "feat/hooks-pre", state: "run",
      status: "exécutant ACP codex · modifie tmrw-policy", account: "openai", cost: "1,12 $", dur: "47 min", ticket: "#84", obj: "t6" },
    { id: "webfetch", title: "Limite de taille WebFetch", repo: "tomorrow-code", branch: "fix/webfetch-cap", state: "pause",
      status: "en pause · fenêtre 5 h de perso à 87 %", account: "perso", cost: "2 % de 5 h", dur: "9 min", ticket: "#86", obj: "t2" },
    { id: "landing", title: "Page tarifs : passer en centimes partout", repo: "sycode-v1", branch: "fix/cents", state: "wait",
      status: "en file · démarre après Router natif", account: "pro", cost: "—", dur: "—", obj: "cents" },
  ],

  delivered: [
    { id: "journal", title: "Journal SQLite en service", repo: "tomorrow-code", state: "ok", status: "livré · PR #91 fusionnée", cost: "0,42 $ équiv.", dur: "1 h 02" },
    { id: "guard", title: "Garde de performance par instructions", repo: "tomorrow-code", state: "ok", status: "livré · PR #77 fusionnée", cost: "1,90 $ équiv.", dur: "2 h 40" },
    { id: "hit", title: "Router natif : mesure du taux de hit", repo: "tomorrow-code", state: "bad", status: "échec · clippy (2 avertissements)", cost: "0,31 $ équiv.", dur: "18 min" },
  ],

  // Frise : minutes depuis 08:00 ; fin null = en cours. now = 14:32.
  timeline: {
    now: 392,
    lanes: {
      bench: [[300, 312, "queue"], [312, 390, "work"], [390, null, "att"]],
      router: [[380, 386, "work"], [386, null, "att"]],
      isolation: [[244, 378, "work"], [378, null, "att"]],
      sse: [[380, null, "work"]],
      ctx: [[388, null, "work"]],
      claudemd: [[371, null, "work"]],
      hooks: [[345, null, "work"]],
      webfetch: [[350, 359, "work"], [359, null, "pause"]],
      landing: [[386, null, "queue"]],
      journal: [[138, 200, "work"]],
      hit: [[107, 125, "work"]],
      guard: [[0, 160, "work"]],
    },
    ends: { journal: [200, "ok"], hit: [125, "bad"], guard: [160, "ok"] },
  },

  today: { cost: "53,10 $", costNote: "équiv., dont 2,10 $ facturés", hit: "91 %", hitNote: "+3 pts sur 7 j", shipped: 2, active: 5 },

  // health : ok | risk | blocked ; autopilot : on | night | off ; pace : tickets fermés par jour sur 14 j.
  objectives: [
    { id: "perf", project: "tomorrow-code", name: "Bloc performance (#54 à #62)", done: 6, total: 9, health: "ok", due: "5 déc", eta: "3 déc",
      autopilot: "on", agents: 2, pace: [1, 0, 2, 1, 1, 0, 1, 2, 0, 1, 1, 0, 1, 1],
      env: { autonomy: "Autonome encadré", mine: ["fusion dans main", "base de perf"], budget: "≤ 20 % de 5 h par session", accounts: "perso, pro", par: 3 } },
    { id: "t2", project: "tomorrow-code", name: "Tranche 2 : journal, outils, contexte et cache", done: 14, total: 22, health: "risk", due: "10 déc", eta: "14 déc",
      autopilot: "on", agents: 3, pace: [2, 1, 1, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 1], lever: "Mettre gemini sur les tests ramène la fin au 11 déc",
      env: { autonomy: "Autonome encadré", mine: ["fusion dans main", "nouvelle dépendance", "réseau hors liste"], budget: "≤ 20 % de 5 h par session · ≤ 35 % de la semaine", accounts: "pro, gemini · perso en secours", par: 3 } },
    { id: "t4", project: "tomorrow-code", name: "Tranche 4 : daemon, cockpit, inbox, Router", done: 2, total: 17, health: "blocked", due: "20 déc", eta: "—",
      autopilot: "off", agents: 0, pace: [0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0], blocker: "3 questions de cadrage sur le Router",
      env: { autonomy: "Direct", mine: ["tout"], budget: "—", accounts: "pro", par: 1 } },
    { id: "t6", project: "tomorrow-code", name: "Tranche 6 : exécutants ACP, canaux, remote", done: 1, total: 12, health: "ok", due: null, eta: "mi-janv.",
      autopilot: "night", agents: 1, pace: [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0],
      env: { autonomy: "Autonome", mine: ["fusion dans main"], budget: "la nuit · ≤ 50 % de 5 h", accounts: "openai-api", par: 2 } },
    { id: "cents", project: "sycode-v1", name: "Tarifs en centimes partout", done: 1, total: 3, health: "ok", due: "6 déc", eta: "2 déc",
      autopilot: "on", agents: 0, pace: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0],
      env: { autonomy: "Autonome encadré", mine: ["fusion dans main", "Stripe en production"], budget: "≤ 10 % de 5 h par session", accounts: "pro", par: 1 } },
    { id: "t7", project: "tomorrow-code", name: "Tranche 7 : parité et bascule", done: 0, total: 9, health: "ok", due: null, eta: "—",
      autopilot: "off", agents: 0, pace: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
      env: { autonomy: "Direct", mine: ["tout"], budget: "—", accounts: "—", par: 1 } },
  ],

  // File d'attention : déjà triée par impact (bloque d'autres travaux, brûle du quota, livraison, hors enveloppe).
  queue: [
    { id: "isolation", kind: "livraison", title: "PR #93 prête à fusionner", ctx: "Isolation des sessions · 412 tests verts, garde de perf verte",
      impact: "débloque 2 tickets", sig: "good", est: "2 min", age: "14 min", action: "Fusionner", obj: "perf", project: "tomorrow-code" },
    { id: "router", kind: "cadrage", title: "3 questions avant de démarrer", ctx: "Router natif · options recommandées présélectionnées",
      impact: "bloque un objectif", sig: "bad", est: "3 min", age: "6 min", action: "Répondre", obj: "t4", project: "tomorrow-code" },
    { id: "budget", kind: "budget", title: "perso à 87 % de sa fenêtre 5 h", ctx: "3 sessions dessus · plein dans 25 min",
      impact: "brûle du quota", sig: "warn", est: "10 s", age: "21 min", action: "Basculer sur pro", project: null },
    { id: "derive", kind: "derive", title: "Tranche 2 finira 4 jours après sa cible", ctx: "prévue le 14 déc pour le 10 déc · le rythme a baissé",
      impact: "échéance en risque", sig: "warn", est: "1 min", age: "52 min", action: "Voir les leviers", obj: "t2", project: "tomorrow-code" },
    { id: "trust", kind: "confiance", title: "Fusionner seul les PR vertes de tomorrow-code ?", ctx: "Tu as accepté 12 fusions vertes d'affilée sans retouche",
      impact: "−6 décisions par semaine", sig: "good", est: "10 s", age: "1 h", action: "Oui, fusionner seul", project: "tomorrow-code" },
    { id: "bench", kind: "permission", title: "Lancer bench/perf.sh baseline", ctx: "Banc de charge 50 sessions · fige la base de perf",
      impact: "hors enveloppe", sig: "", est: "30 s", age: "2 min", action: "Autoriser", obj: "perf", project: "tomorrow-code" },
  ],

  // Briefing depuis la dernière visite et fil d'avancée.
  briefing: { since: "hier 19:40", delivered: 3, repaired: 1, agentTime: "6 h 20", quota: "41 % de la semaine de perso", humanTime: "7 min" },
  feed: [
    { t: "14:18", obj: "perf", kind: "att", text: "PR #93 soumise : Isolation des sessions" },
    { t: "13:40", obj: "t2", kind: "warn", text: "Prévision repoussée au 14 déc, rythme en baisse" },
    { t: "11:20", obj: "t2", kind: "ok", text: "#91 livré : Journal SQLite en service" },
    { t: "10:21", obj: "t4", kind: "att", text: "#71 en attente de 3 réponses de cadrage" },
    { t: "10:05", obj: "perf", kind: "bad", text: "Échec clippy sur la mesure du hit, relancé seul" },
    { t: "02:14", obj: "t6", kind: "ok", text: "Pilote de nuit : #84 avancé de 3 étapes" },
    { t: "08:12", obj: "perf", kind: "ok", text: "#77 livré : Garde de performance" },
  ],

  tickets: [
    { id: "#55", title: "Isolation des sessions", obj: "perf", state: "att", gh: "PR #93", session: "isolation" },
    { id: "#59", title: "Borne du contexte par session", obj: "t2", state: "run", gh: "issue #59", session: "ctx" },
    { id: "#62", title: "Banc de charge 50 sessions", obj: "perf", state: "att", gh: "issue #62", session: "bench" },
    { id: "#71", title: "Router natif", obj: "t4", state: "att", gh: "issue #71", session: "router" },
    { id: "#79", title: "CLAUDE.md dans le préfixe", obj: "t2", state: "run", gh: "issue #79", session: "claudemd" },
    { id: "#84", title: "Hooks PreToolUse", obj: "t6", state: "run", gh: "issue #84", session: "hooks" },
    { id: "#86", title: "Limite de taille WebFetch", obj: "t2", state: "pause", gh: "issue #86", session: "webfetch" },
    { id: "#87", title: "Banc comparatif contre Claude Code", obj: "t2", state: "wait", gh: "issue #87", session: null },
    { id: "#88", title: "Parseur SSE Gemini : blocs thought coupés", obj: "t2", state: "run", gh: "issue #88", session: "sse" },
    { id: "#91", title: "Journal SQLite en service", obj: "perf", state: "ok", gh: "PR #91", session: "journal" },
  ],

  devices: [
    { name: "atlas", kind: "laptop", detail: "Firefox · Linux · 127.0.0.1", seen: "maintenant", current: true },
    { name: "Pixel 9", kind: "phone", detail: "Chrome · Android · Tailscale 100.84.12.7", seen: "il y a 2 h" },
    { name: "iPad salon", kind: "laptop", detail: "Safari · iPadOS · Tailscale 100.84.12.31", seen: "il y a 9 j" },
  ],

  audit: [
    { t: "14:32", kind: "human", label: "Accord humain", text: "<code>bench/perf.sh baseline</code> autorisé une fois", session: "Banc de charge 50 sessions" },
    { t: "14:29", kind: "secret", label: "Secret masqué", text: "<code>ANTHROPIC_API_KEY</code> retiré d'une sortie de <code>env</code>", session: "Corrige le parseur SSE Gemini" },
    { t: "14:21", kind: "judge", label: "Juge", text: "<code>curl https://api.github.com/…</code> autorisé : lecture seule, domaine connu", session: "Hooks PreToolUse" },
    { t: "14:08", kind: "deny", label: "Refus par règle", text: "<code>rm -rf target/</code> hors du worktree : règle <code>deny Bash(rm -rf *)</code>", session: "Borne du contexte" },
    { t: "13:55", kind: "sandbox", label: "Sandbox", text: "écriture bloquée dans <code>~/.cargo/config.toml</code>", session: "CLAUDE.md dans le préfixe" },
    { t: "13:41", kind: "untrusted", label: "Contenu non fiable", text: "instruction trouvée dans une page WebFetch, traitée comme donnée", session: "Limite de taille WebFetch" },
    { t: "13:12", kind: "rule", label: "Règle appliquée", text: "<code>allow Bash(cargo test *)</code> · 14 appels", session: "Corrige le parseur SSE Gemini" },
  ],

  history: [
    { day: "Aujourd'hui", items: [
      { title: "Journal SQLite en service", state: "ok", result: "PR #91 fusionnée · 6 fichiers · 112 tests verts", repo: "tomorrow-code", cost: "0,42 $", dur: "1 h 02", at: "11:20" },
      { title: "Router natif : mesure du taux de hit", state: "bad", result: "échec · clippy, 2 avertissements dans router.rs", repo: "tomorrow-code", cost: "0,31 $", dur: "18 min", at: "10:05" },
      { title: "Garde de performance par instructions", state: "ok", result: "PR #77 fusionnée · base de perf refaite", repo: "tomorrow-code", cost: "1,90 $", dur: "2 h 40", at: "08:12" },
    ] },
    { day: "Hier", items: [
      { title: "Gemini et endpoints compatibles OpenAI", state: "ok", result: "PR #65 fusionnée · 3 providers, 48 tests", repo: "tomorrow-code", cost: "3,40 $", dur: "4 h 05", at: "21:44" },
      { title: "Réponses aux commentaires LinkedIn", state: "ok", result: "12 brouillons, 0 envoyé", repo: "sycode-v1", cost: "0,22 $", dur: "14 min", at: "09:30" },
      { title: "Shader d'eau low-poly", state: "pause", result: "abandonnée · reprise possible", repo: "lowpoly-engine", cost: "0,85 $", dur: "33 min", at: "08:02" },
    ] },
    { day: "Mercredi 26 novembre", items: [
      { title: "Ordre des blocs suivants", state: "ok", result: "docs : decisions.md · PR #67", repo: "tomorrow-code", cost: "0,18 $", dur: "11 min", at: "17:10" },
      { title: "Banc de charge 50 sessions et garde bloquante", state: "ok", result: "PR #66 fusionnée · bench/perf.sh", repo: "tomorrow-code", cost: "2,75 $", dur: "3 h 12", at: "15:02" },
    ] },
  ],
};

// Générateur déterministe pour l'état « charge extrême » (?etat=charge) : 50 sessions,
// une longue file de décisions et 30 jours de journal. Même graine, mêmes données.
(() => {
  if (new URLSearchParams(location.search).get("etat") !== "charge") return;
  const D = window.TMRW_DATA;
  let seed = 20261130; const rnd = () => (seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648;
  const pick = a => a[Math.floor(rnd() * a.length)];
  const PJ = [["tomorrow-code", ["perf", "t2", "t4"], .6], ["sycode-v1", [null], .25], ["lowpoly-engine", [null], .15]];
  const VERB = ["Corrige", "Ajoute", "Mesure", "Borne", "Réécrit", "Teste", "Documente", "Simplifie", "Accélère", "Migre"];
  const THING = ["le parseur SSE", "la compaction", "le cache de préfixe", "les hooks PreToolUse", "le journal SQLite", "la bascule de compte", "le Router", "le banc de charge", "les worktrees", "la palette", "l'import glTF", "le webhook Stripe", "le devis en centimes", "les règles .claude", "le sandbox réseau"];
  const STATES = [["run", "au travail", .5], ["att", "attend ta décision", .14], ["wait", "en file", .16], ["pause", "en pause · quota", .08], ["bad", "échec · à relancer", .07], ["ok", "livrée", .05]];
  const choose = w => { let r = rnd(), acc = 0; for (const x of w) { acc += x[x.length - 1]; if (r < acc) return x; } return w[0]; };
  for (let i = 0; i < 50; i++) {
    const [repo, objs] = choose(PJ), [state, status] = choose(STATES), m = 2 + Math.floor(rnd() * 230);
    D.sessions.push({ id: "g" + i, title: `${pick(VERB)} ${pick(THING)}`, repo, branch: `tmrw/g-${i}`, state, status, account: pick(["perso", "pro", "openai-api", "gemini"]),
      cost: `${1 + Math.floor(rnd() * 9)} % de 5 h`, dur: m >= 60 ? `${Math.floor(m / 60)} h ${String(m % 60).padStart(2, "0")}` : `${m} min`, ticket: "#" + (100 + i), obj: pick(objs) });
  }
  const KINDS = [["permission", "Autoriser", "", "hors enveloppe"], ["question", "Répondre", "", "bloque une session"], ["livraison", "Fusionner", "good", "débloque un ticket"], ["question", "Répondre", "", "bloque une session"]];
  for (let i = 0; i < 36; i++) {
    const [kind, action, sig, impact] = pick(KINDS), [repo, objs] = choose(PJ);
    D.queue.push({ id: "gq" + i, kind, title: `${pick(VERB)} ${pick(THING)} : ${kind === "livraison" ? "PR prête" : kind === "budget" ? "compte à 90 %" : "attend ton accord"}`, ctx: `${repo} · session #${100 + i}`,
      impact, sig, est: pick(["10 s", "30 s", "1 min", "3 min"]), age: `${1 + Math.floor(rnd() * 180)} min`, action, obj: pick(objs), project: repo });
  }
  const days = ["Lundi 24 novembre", "Dimanche 23 novembre", "Samedi 22 novembre"];
  for (let d = 0; d < 27; d++) D.history.push({ day: d < 3 ? days[d] : `${21 - d + 30 > 30 ? 21 - d : 21 - d + 31} ${21 - d > 0 ? "novembre" : "octobre"}`, items: Array.from({ length: 8 + Math.floor(rnd() * 14) }, () => {
    const [repo] = choose(PJ), st = pick(["ok", "ok", "ok", "ok", "bad", "pause"]);
    return { title: `${pick(VERB)} ${pick(THING)}`, state: st, result: st === "ok" ? "PR fusionnée · tests verts" : st === "bad" ? "échec · tests rouges" : "abandonnée", repo, cost: `${(rnd() * 3).toFixed(2).replace(".", ",")} $`, dur: `${5 + Math.floor(rnd() * 120)} min`, at: `${String(8 + Math.floor(rnd() * 14)).padStart(2, "0")}:${String(Math.floor(rnd() * 60)).padStart(2, "0")}` };
  }) });
})();
