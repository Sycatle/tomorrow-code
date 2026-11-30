// Coque commune des maquettes : thème, rail, onglets mobiles, palette Ctrl-K, toast, hôte et hors ligne.
(() => {
  const store = {
    get(k, d) { try { const v = sessionStorage.getItem(k) ?? localStorage.getItem(k); return v === null ? d : JSON.parse(v); } catch (e) { return d; } },
    set(k, v, session) { try { (session ? sessionStorage : localStorage).setItem(k, JSON.stringify(v)); } catch (e) {} },
  };

  // Thème appliqué avant le premier rendu.
  const THEMES = ["system", "dark", "light", "contrast"];
  const THEME_NAMES = { system: "Système", dark: "Sombre", light: "Clair", contrast: "Contraste" };
  function applyTheme(t) {
    if (t === "system") document.documentElement.removeAttribute("data-theme");
    else document.documentElement.dataset.theme = t;
  }
  applyTheme(new URLSearchParams(location.search).get("theme") || store.get("tmrw-theme", "system"));

  const P = {
    dash: '<rect width="7" height="9" x="3" y="3" rx="1"/><rect width="7" height="5" x="14" y="3" rx="1"/><rect width="7" height="9" x="14" y="12" rx="1"/><rect width="7" height="5" x="3" y="16" rx="1"/>',
    inbox: '<polyline points="22 12 16 12 14 15 10 15 8 12 2 12"/><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/>',
    history: '<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/>',
    calendar: '<rect x="3" y="4" width="18" height="18" rx="2"/><path d="M16 2v4M8 2v4M3 10h18"/>',
    target: '<circle cx="12" cy="12" r="10"/><circle cx="12" cy="12" r="6"/><circle cx="12" cy="12" r="2"/>',
    gauge: '<path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/>',
    shield: '<path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/>',
    plus: '<path d="M5 12h14"/><path d="M12 5v14"/>',
    search: '<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>',
    contrast: '<circle cx="12" cy="12" r="10"/><path d="M12 18a6 6 0 0 0 0-12v12z"/>',
    stop: '<rect width="14" height="14" x="5" y="5" rx="1"/>',
    undo: '<path d="M3 7v6h6"/><path d="M21 17a9 9 0 0 0-9-9 9 9 0 0 0-6 2.3L3 13"/>',
    up: '<path d="m5 12 7-7 7 7"/><path d="M12 19V5"/>',
    panel: '<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M15 3v18"/>',
    check: '<path d="M20 6 9 17l-5-5"/>',
    minus: '<path d="M5 12h14"/>',
    settings: '<path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/>',
    bell: '<path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"/><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"/>',
    layers: '<path d="m12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83Z"/><path d="m22 17.65-9.17 4.16a2 2 0 0 1-1.66 0L2 17.65"/><path d="m22 12.65-9.17 4.16a2 2 0 0 1-1.66 0L2 12.65"/>',
    x: '<path d="M18 6 6 18"/><path d="m6 6 12 12"/>',
    right: '<path d="m9 18 6-6-6-6"/>',
    left: '<path d="m15 18-6-6 6-6"/>',
    down: '<path d="m6 9 6 6 6-6"/>',
    pr: '<circle cx="18" cy="18" r="3"/><circle cx="6" cy="6" r="3"/><path d="M13 6h3a2 2 0 0 1 2 2v7"/><line x1="6" x2="6" y1="9" y2="21"/>',
    terminal: '<polyline points="4 17 10 11 4 5"/><line x1="12" x2="20" y1="19" y2="19"/>',
    file: '<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>',
    help: '<circle cx="12" cy="12" r="10"/><path d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3"/><path d="M12 17h.01"/>',
    alert: '<path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"/><path d="M12 9v4"/><path d="M12 17h.01"/>',
    phone: '<rect width="14" height="20" x="5" y="2" rx="2" ry="2"/><path d="M12 18h.01"/>',
    laptop: '<rect width="20" height="14" x="2" y="3" rx="2"/><line x1="8" x2="16" y1="21" y2="21"/><line x1="12" x2="12" y1="17" y2="21"/>',
    server: '<rect width="20" height="8" x="2" y="2" rx="2" ry="2"/><rect width="20" height="8" x="2" y="14" rx="2" ry="2"/><line x1="6" x2="6.01" y1="6" y2="6"/><line x1="6" x2="6.01" y1="18" y2="18"/>',
    users: '<path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M22 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/>',
    branch: '<line x1="6" x2="6" y1="3" y2="15"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/>',
    qr: '<rect width="5" height="5" x="3" y="3" rx="1"/><rect width="5" height="5" x="16" y="3" rx="1"/><rect width="5" height="5" x="3" y="16" rx="1"/><path d="M21 16h-3a2 2 0 0 0-2 2v3"/><path d="M21 21v.01"/><path d="M12 7v3a2 2 0 0 1-2 2H7"/><path d="M3 12h.01"/><path d="M12 3h.01"/><path d="M12 16v.01"/><path d="M16 12h1"/><path d="M21 12v.01"/><path d="M12 21v-1"/>',
    wifioff: '<path d="M12 20h.01"/><path d="M8.5 16.429a5 5 0 0 1 7 0"/><path d="M5 12.859a10 10 0 0 1 5.17-2.69"/><path d="M19 12.859a10 10 0 0 0-2.007-1.523"/><path d="M2 8.82a15 15 0 0 1 4.177-2.643"/><path d="M22 8.82a15 15 0 0 0-11.288-3.764"/><path d="m2 2 20 20"/>',
    more: '<circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/><circle cx="5" cy="12" r="1"/>',
    ext: '<path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>',
    ban: '<circle cx="12" cy="12" r="10"/><path d="m4.9 4.9 14.2 14.2"/>',
    sel: '<path d="m7 15 5 5 5-5"/><path d="m7 9 5-5 5 5"/>',
    play: '<polygon points="6 3 20 12 6 21 6 3"/>',
    pause: '<rect x="14" y="4" width="4" height="16" rx="1"/><rect x="6" y="4" width="4" height="16" rx="1"/>',
    wand: '<path d="m21.64 3.64-1.28-1.28a1.21 1.21 0 0 0-1.72 0L2.36 18.64a1.21 1.21 0 0 0 0 1.72l1.28 1.28a1.2 1.2 0 0 0 1.72 0L21.64 5.36a1.2 1.2 0 0 0 0-1.72"/><path d="m14 7 3 3"/><path d="M5 6v4"/><path d="M19 14v4"/><path d="M10 2v2"/><path d="M7 8H3"/><path d="M21 16h-4"/><path d="M11 3H9"/>',
    clip: '<path d="m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48"/>',
    mic: '<path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/><path d="M19 10v2a7 7 0 0 1-14 0v-2"/><line x1="12" x2="12" y1="19" y2="22"/>',
    folder: '<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>',
    bot: '<path d="M12 8V4H8"/><rect width="16" height="12" x="4" y="8" rx="2"/><path d="M2 14h2"/><path d="M20 14h2"/><path d="M15 13v2"/><path d="M9 13v2"/>',
    image: '<rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>',
    lock: '<rect width="18" height="11" x="3" y="11" rx="2" ry="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>',
    zap: '<path d="M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"/>',
    user: '<circle cx="12" cy="8" r="5"/><path d="M20 21a8 8 0 0 0-16 0"/>',
    at: '<circle cx="12" cy="12" r="4"/><path d="M16 8v5a3 3 0 0 0 6 0v-1a10 10 0 1 0-4 8"/>',
    slash: '<rect width="18" height="18" x="3" y="3" rx="2"/><line x1="9" x2="15" y1="15" y2="9"/>',
    code: '<polyline points="16 18 22 12 16 6"/><polyline points="8 6 2 12 8 18"/>',
    gitfork: '<circle cx="12" cy="18" r="3"/><circle cx="6" cy="6" r="3"/><circle cx="18" cy="6" r="3"/><path d="M18 9v2c0 .6-.4 1-1 1H7c-.6 0-1-.4-1-1V9"/><path d="M12 12v3"/>',
  };
  // Logos des fournisseurs (Simple Icons, CC0) : couleur de marque, sauf OpenAI, GitHub et Anthropic en couleur du texte.
  const LOGO = {
    claude: ['m4.7144 15.9555 4.7174-2.6471.079-.2307-.079-.1275h-.2307l-.7893-.0486-2.6956-.0729-2.3375-.0971-2.2646-.1214-.5707-.1215-.5343-.7042.0546-.3522.4797-.3218.686.0608 1.5179.1032 2.2767.1578 1.6514.0972 2.4468.255h.3886l.0546-.1579-.1336-.0971-.1032-.0972L6.973 9.8356l-2.55-1.6879-1.3356-.9714-.7225-.4918-.3643-.4614-.1578-1.0078.6557-.7225.8803.0607.2246.0607.8925.686 1.9064 1.4754 2.4893 1.8336.3643.3035.1457-.1032.0182-.0728-.164-.2733-1.3539-2.4467-1.445-2.4893-.6435-1.032-.17-.6194c-.0607-.255-.1032-.4674-.1032-.7285L6.287.1335 6.6997 0l.9957.1336.419.3642.6192 1.4147 1.0018 2.2282 1.5543 3.0296.4553.8985.2429.8318.091.255h.1579v-.1457l.1275-1.706.2368-2.0947.2307-2.6957.0789-.7589.3764-.9107.7468-.4918.5828.2793.4797.686-.0668.4433-.2853 1.8517-.5586 2.9021-.3643 1.9429h.2125l.2429-.2429.9835-1.3053 1.6514-2.0643.7286-.8196.85-.9046.5464-.4311h1.0321l.759 1.1293-.34 1.1657-1.0625 1.3478-.8804 1.1414-1.2628 1.7-.7893 1.36.0729.1093.1882-.0183 2.8535-.607 1.5421-.2794 1.8396-.3157.8318.3886.091.3946-.3278.8075-1.967.4857-2.3072.4614-3.4364.8136-.0425.0304.0486.0607 1.5482.1457.6618.0364h1.621l3.0175.2247.7892.522.4736.6376-.079.4857-1.2142.6193-1.6393-.3886-3.825-.9107-1.3113-.3279h-.1822v.1093l1.0929 1.0686 2.0035 1.8092 2.5075 2.3314.1275.5768-.3218.4554-.34-.0486-2.2039-1.6575-.85-.7468-1.9246-1.621h-.1275v.17l.4432.6496 2.3436 3.5214.1214 1.0807-.17.3521-.6071.2125-.6679-.1214-1.3721-1.9246L14.38 17.959l-1.1414-1.9428-.1397.079-.674 7.2552-.3156.3703-.7286.2793-.6071-.4614-.3218-.7468.3218-1.4753.3886-1.9246.3157-1.53.2853-1.9004.17-.6314-.0121-.0425-.1397.0182-1.4328 1.9672-2.1796 2.9446-1.7243 1.8456-.4128.164-.7164-.3704.0667-.6618.4008-.5889 2.386-3.0357 1.4389-1.882.929-1.0868-.0062-.1579h-.0546l-6.3385 4.1164-1.1293.1457-.4857-.4554.0608-.7467.2307-.2429 1.9064-1.3114Z', "#D97757"],
    openai: ['M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z', "currentColor"],
    gemini: ['M11.04 19.32Q12 21.51 12 24q0-2.49.93-4.68.96-2.19 2.58-3.81t3.81-2.55Q21.51 12 24 12q-2.49 0-4.68-.93a12.3 12.3 0 0 1-3.81-2.58 12.3 12.3 0 0 1-2.58-3.81Q12 2.49 12 0q0 2.49-.96 4.68-.93 2.19-2.55 3.81a12.3 12.3 0 0 1-3.81 2.58Q2.49 12 0 12q2.49 0 4.68.96 2.19.93 3.81 2.55t2.55 3.81', "url(#g-gem)"],
    github: ['M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12', "currentColor"],
    anthropic: ['M17.3041 3.541h-3.6718l6.696 16.918H24Zm-10.6082 0L0 20.459h3.7442l1.3693-3.5527h7.0052l1.3693 3.5528h3.7442L10.5363 3.5409Zm-.3712 10.2232 2.2914-5.9456 2.2914 5.9456Z', "currentColor"],
  };
  const GEM = '<defs><linearGradient id="g-gem" x1="0" y1="1" x2="1" y2="0"><stop offset="0" stop-color="#1C7DFF"/><stop offset=".5" stop-color="#9168C0"/><stop offset="1" stop-color="#EE4D5D"/></linearGradient></defs>';
  const icon = (n, cls = "") => LOGO[n]
    ? `<svg class="i logo ${cls}" viewBox="0 0 24 24" aria-hidden="true">${n === "gemini" ? GEM : ""}<path d="${LOGO[n][0]}" fill="${LOGO[n][1]}" stroke="none"/></svg>`
    : `<svg class="i ${cls}" viewBox="0 0 24 24" aria-hidden="true">${P[n] || ""}</svg>`;

  // Menu « même squelette » : Piloter dans les deux contextes ; un projet ajoute Construire et Projet ;
  // Capacité et Système restent globaux (rangés sous « Global » dans un projet).
  const PILOT = [
    { id: "today", href: "index.html", name: "Vue", icon: "dash", key: "a" },
    { id: "objectifs", href: "objectifs.html", name: "Objectifs", icon: "target", key: "o" },
    { id: "tickets", href: "tickets.html", name: "Tickets", icon: "inbox", key: "t" },
    { id: "sessions", href: "sessions.html", name: "Sessions", icon: "layers", key: "e" },
  ];
  const BUILD = [
    { id: "projet", href: "projet.html", name: "Code", icon: "code", key: "k" },
    { id: "prs", href: "prs.html", name: "Pull requests", icon: "pr", key: "p" },
    { id: "extensions", href: "extensions.html", name: "Extensions", icon: "ext", key: "x" },
  ];
  const EXPLORE = [
    { id: "capacite", href: "comptes.html", name: "Capacité", icon: "gauge", key: "c" },
    { id: "journal", href: "historique.html", name: "Journal", icon: "history", key: "j" },
    { id: "reglages", href: "reglages.html", name: "Réglages", icon: "settings", key: "r" },
    { id: "systeme", href: "securite.html", name: "Système", icon: "shield", key: "y" },
  ];
  const ALL = [...PILOT, ...BUILD, ...EXPLORE];
  // Écrans de détail : l'entrée de menu de leur parent reste allumée.
  const PARENT = { session: "sessions", livraison: "prs", inbox: "today", objectif: "objectifs", comptes: "capacite", historique: "journal", securite: "systeme" };
  const PRS = { "tomorrow-code": 3, "sycode-v1": 1, "lowpoly-engine": 0 };
  const MODE = { "sycode-v1": "prudent", "lowpoly-engine": "nuit" };

  const D = window.TMRW_DATA;
  // Contexte courant : ?p= prioritaire, sinon le dernier choisi ; vide = tous les projets.
  const scope = new URLSearchParams(location.search).get("p") ?? store.get("tmrw-proj", "");
  const pending = () => store.get("tmrw-pending", 5);
  function setPending(n) {
    store.set("tmrw-pending", Math.max(0, n), true);
    document.querySelectorAll("[data-count]").forEach(el => { el.textContent = pending() || ""; });
    const base = document.title.replace(/^\(\d+\)\s*/, "");
    document.title = pending() ? `(${pending()}) ${base}` : base;
  }

  // ---------- Toast avec annulation ----------
  let toastTimer;
  function toast(msg, { undo, ms = 5000 } = {}) {
    const t = document.getElementById("toast");
    clearTimeout(toastTimer);
    t.innerHTML = `<span>${msg}</span>` + (undo ? `<span class="bar"><i style="width:100%"></i></span><button type="button">Annuler</button>` : "");
    t.hidden = false;
    if (undo) {
      const bar = t.querySelector(".bar i");
      requestAnimationFrame(() => { bar.style.transitionDuration = ms + "ms"; bar.style.width = "0%"; });
      t.querySelector("button").onclick = () => { clearTimeout(toastTimer); t.hidden = true; undo(); };
    }
    toastTimer = setTimeout(() => { t.hidden = true; }, ms);
  }

  // ---------- Hôte et hors ligne ----------
  function setOffline(on, hostName) {
    document.body.classList.toggle("offline", on);
    const b = document.getElementById("banner");
    b.hidden = !on;
    if (on) b.innerHTML = `${icon("wifioff")}<span><b>Déconnecté de ${hostName}</b> · reconnexion dans 4 s… Dernier état reçu à 14:32, actions désactivées.</span><span style="margin-left:auto"></span><button class="btn sm" type="button" data-reconnect>Réessayer</button>`;
  }

  // ---------- États simulés : ?etat=chargement|vide|erreur|hors-ligne ----------
  const ETATS = { normal: "normal", chargement: "chargement", vide: "vide / premier lancement", erreur: "erreur du daemon", "hors-ligne": "hors ligne", charge: "charge extrême (50 sessions de plus)" };
  const ETAT = new URLSearchParams(location.search).get("etat") || "normal";
  const EMPTY = {
    objectifs: ["Aucun objectif", "Un objectif, c'est un jalon de ton tracker (GitHub, Linear) ou une section de <code>docs/backlog.md</code>. tmrw le suit, il ne le remplace pas.", [["Relier GitHub", "Jalons de sycatle/tomorrow-code importés : 4"], ["Créer docs/backlog.md", "Fichier créé avec un premier jalon vide"]]],
    comptes: ["Aucun compte", "Connecte un abonnement (Claude, ChatGPT) ou une clé API. tmrw lit aussi les connexions existantes de Claude Code et Codex.", [["Détecter les comptes", "perso (Max 20×) trouvé dans ~/.claude"], ["Ajouter une clé API", "Clé enregistrée dans le trousseau d'atlas"]]],
    historique: ["Rien dans le journal", "Chaque session terminée y laisse son récit, ses preuves et son coût. Le bilan de la semaine se remplit tout seul.", [["Lancer une session", ""]]],
    securite: ["Un seul appareil", "Tu ne peux piloter atlas que depuis cette machine. Appaire ton téléphone pour trancher les décisions en déplacement.", [["Appairer un appareil", ""]]],
  };
  function onboarding() {
    const step = (n, done, t, d, act = "") => `<div class="ob-step ${done ? "done" : ""}"><span class="ob-n">${done ? icon("check") : n}</span><span><b>${t}</b><small>${d}</small></span>${act}</div>`;
    return `<div class="onb card"><h2>Bienvenue sur tmrw</h2><p class="muted">Trois étapes, et tes agents travaillent pendant que tu fais autre chose. Tout ce que Claude Code connaît déjà est repris tel quel.</p>
      ${step(1, true, "Compte Claude détecté", "perso (Max 20×) trouvé dans ~/.claude · utilisé tel quel, rien à recopier")}
      ${step(2, true, "Tes habitudes importées", "CLAUDE.md global, 12 skills, 6 agents, 4 serveurs MCP, tes règles de permission")}
      ${step(3, false, "Ajouter un projet", "3 dépôts trouvés dans ~/Workspace", `<span class="ob-acts">${["tomorrow-code", "sycode-v1", "lowpoly-engine"].map(x => `<button class="btn sm" type="button" data-onb-add="${x}">${icon("plus")}${x}</button>`).join("")}<button class="btn sm ghost" type="button" data-add-project>Autre…</button></span>`)}
      ${step(4, false, "Lancer une première session", "Décris un travail ; tmrw choisit le modèle et le compte, et te rend la main seulement quand il le faut")}
    </div>`;
  }
  function applyEtat(page) {
    if (ETAT === "normal") return;
    document.body.classList.add("etat-" + ETAT);
    document.body.insertAdjacentHTML("beforeend", `<a class="etat-pill" href="${location.pathname.split("/").pop()}" title="Revenir à l'état normal">État simulé : ${ETATS[ETAT]} ${icon("x")}</a>`);
    const main = document.querySelector("main.page");
    if (ETAT === "hors-ligne") setOffline(true, "atlas");
    if (ETAT === "erreur") {
      const b = document.getElementById("banner"); b.hidden = false; b.classList.add("err");
      b.innerHTML = `${icon("alert")}<span><b>Le daemon d'atlas a répondu par une erreur</b> · journal verrouillé (SQLITE_BUSY) pendant une sauvegarde. Les données affichées datent de 14:32 ; nouvel essai dans 3 s.</span><span style="margin-left:auto"></span><button class="btn sm ghost" type="button" data-diag>Détails</button><button class="btn sm" type="button" data-reconnect>Réessayer</button>`;
    }
    if (ETAT === "vide" && main) {
      const ph = main.querySelector(".page-head p"); if (ph && page !== "today") ph.textContent = "Rien pour l'instant";
      main.querySelectorAll(".page-head .seg").forEach(x => x.remove());
      const head = main.querySelector(".page-head")?.outerHTML || "";
      if (page === "today") main.innerHTML = head + onboarding();
      else if (EMPTY[page]) { const [t, d, acts] = EMPTY[page]; main.innerHTML = head + `<div class="card empty-big"><b>${t}</b><p>${d}</p><div class="ob-acts">${acts.map(([a, r], i) => `<button class="btn sm ${i ? "ghost" : "primary"}" type="button" data-empty-act="${r || a}">${a}</button>`).join("")}</div></div>`; }
    }
  }

  // ---------- Palette Ctrl-K ----------
  function paletteItems() {
    const go = ALL.map(p => ({ grp: "Aller à", label: p.name, hint: `g ${p.key}`, run: () => location.href = p.href }));
    const projects = D.projects.map(p => ({ grp: "Projets", label: p.id, hint: p.path, run: () => location.href = `index.html?p=${p.id}` }));
    const sessions = D.sessions.map(s => ({ grp: "Sessions", label: s.title, hint: s.status, run: () => location.href = "session.html" }));
    const actions = [
      { grp: "Actions", label: "Nouvelle session", hint: "n", run: () => location.href = "nouvelle.html" },
      { grp: "Actions", label: "Appairer un appareil", hint: "QR code", run: () => location.href = "securite.html#pair" },
      ...THEMES.map(t => ({ grp: "Actions", label: `Thème : ${THEME_NAMES[t]}`, hint: "", run: () => { store.set("tmrw-theme", t); applyTheme(t); } })),
      ...Object.entries(ETATS).map(([k, n]) => ({ grp: "États (maquette)", label: `État : ${n}`, hint: k === ETAT ? "actif" : "", run: () => { const u = new URL(location.href); k === "normal" ? u.searchParams.delete("etat") : u.searchParams.set("etat", k); location.href = u.href; } })),
    ];
    const accounts = D.accounts.map(a => ({ grp: "Comptes", label: `Basculer sur ${a.name}`, hint: `${a.provider} · ${a.plan}`, icon: a.logo, run: () => toast(`Les nouvelles sessions partent sur ${a.name}`) }));
    return [...go, ...projects, ...actions, ...sessions, ...accounts];
  }
  let palSel = 0, palList = [];
  function renderPalette(q) {
    const all = paletteItems();
    const n = q.trim().toLowerCase();
    palList = n ? all.filter(i => (i.label + " " + i.hint + " " + i.grp).toLowerCase().includes(n)) : all;
    palSel = Math.min(palSel, Math.max(0, palList.length - 1));
    let html = "", grp = "";
    palList.forEach((it, i) => {
      if (it.grp !== grp) { grp = it.grp; html += `<li class="grp">${grp}</li>`; }
      html += `<li class="opt" role="option" data-i="${i}" aria-selected="${i === palSel}">${it.label}<small>${it.hint}</small></li>`;
    });
    document.querySelector(".palette ul").innerHTML = html || `<li class="empty">Aucun résultat</li>`;
    document.querySelector('.palette li[aria-selected="true"]')?.scrollIntoView({ block: "nearest" });
  }
  function openPalette() {
    const s = document.getElementById("palette");
    s.hidden = false; palSel = 0;
    const input = s.querySelector("input"); input.value = ""; renderPalette(""); input.focus();
  }
  const closePalette = () => { document.getElementById("palette").hidden = true; };

  // ---------- Coque ----------
  // ---------- Nouveau projet ----------
  // Trois sources : dossier neuf dans le workspace, dossier existant, clone GitHub. tmrw détecte le reste.
  function openNewProject() {
    document.getElementById("np")?.remove();
    const WS = "~/Workspace";
    const FOUND = [
      { path: "~/Workspace/sycode-site", det: [["ok", "git · branche main"], ["ok", "GitHub : sycatle/sycode-site"], ["ok", ".claude/ : 2 skills, 1 agent"], ["ok", "CLAUDE.md"], ["ok", "4 milestones GitHub → objectifs"]] },
      { path: "~/Workspace/notes-cli", det: [["ok", "git · branche dev"], ["muted", "pas de dépôt GitHub"], ["ok", "docs/backlog.md → 2 objectifs"], ["muted", "pas de .claude/"]] },
      { path: "~/Downloads/proto-3d", det: [["muted", "pas de git : tmrw peut l'initialiser"], ["muted", "aucun ticket trouvé"]] },
    ];
    const REPOS = ["sycatle/sycode-site", "sycatle/dotfiles", "lowpoly-labs/tools", "lowpoly-labs/studio"];
    document.body.insertAdjacentHTML("beforeend", `
      <div class="scrim" id="np"><div class="modal np" role="dialog" aria-label="Nouveau projet">
        <div class="np-h"><b>Nouveau projet</b><button class="btn ghost icon sm" type="button" data-np-x title="Fermer">${icon("x")}</button></div>
        <div class="seg np-tabs" role="tablist">
          <button type="button" aria-pressed="true" data-np="new">Nouveau dossier</button>
          <button type="button" aria-pressed="false" data-np="open">Dossier existant</button>
          <button type="button" aria-pressed="false" data-np="clone">Cloner</button>
        </div>
        <div class="np-b" id="np-b"></div>
        <div class="np-f"><label class="np-host">Hôte <select>${D.hosts.filter(x => x.online).map(x => `<option>${x.name}</option>`).join("")}</select></label><span class="sp"></span><button class="btn ghost" type="button" data-np-x>Annuler</button><button class="btn primary" type="button" data-np-go>Créer le projet</button></div>
      </div></div>`);
    const root = document.getElementById("np"), body = root.querySelector("#np-b");
    let tab = "new", pick = 0;
    const det = list => `<ul class="np-det">${list.map(([c, t]) => `<li class="${c}">${icon(c === "ok" ? "check" : "minus")}${t}</li>`).join("")}</ul>`;
    function render() {
      if (tab === "new") {
        body.innerHTML = `<label class="fld"><span>Nom</span><input class="input" id="np-name" value="mon-projet" spellcheck="false"></label>
          <p class="np-path mono" id="np-path">${WS}/mon-projet</p>
          <label class="np-opt"><input type="checkbox" checked> Initialiser git</label>
          <label class="np-opt"><input type="checkbox" id="np-gh"> Créer le dépôt GitHub <span class="muted">sycatle/<span id="np-gh-n">mon-projet</span> · privé</span></label>
          <label class="np-opt"><input type="checkbox" checked> Ajouter un CLAUDE.md de départ</label>
          <p class="np-hint">Le dossier workspace se change dans Réglages › Projets.</p>`;
        body.querySelector("#np-name").addEventListener("input", e => { const v = e.target.value.trim().replace(/\s+/g, "-").toLowerCase() || "mon-projet"; body.querySelector("#np-path").textContent = `${WS}/${v}`; body.querySelector("#np-gh-n").textContent = v; });
      } else if (tab === "open") {
        body.innerHTML = `<label class="fld"><span>Dossier</span><input class="input mono" value="${FOUND[pick].path}" spellcheck="false"></label>
          <div class="np-list">${FOUND.map((f, i) => `<button type="button" class="${i === pick ? "on" : ""}" data-pick="${i}">${icon("folder")}<span class="mono">${f.path}</span></button>`).join("")}</div>
          <div class="label">Détecté</div>${det(FOUND[pick].det)}`;
      } else {
        body.innerHTML = `<label class="fld"><span>Dépôt</span><input class="input mono" value="${REPOS[pick] || REPOS[0]}" spellcheck="false"></label>
          <div class="np-list">${REPOS.map((r, i) => `<button type="button" class="${i === pick ? "on" : ""}" data-pick="${i}">${icon("github")}<span class="mono">${r}</span></button>`).join("")}</div>
          <p class="np-path mono">${WS}/${(REPOS[pick] || REPOS[0]).split("/")[1]}</p>`;
      }
      root.querySelector("[data-np-go]").textContent = tab === "new" ? "Créer le projet" : tab === "open" ? "Ajouter le projet" : "Cloner et ajouter";
    }
    root.addEventListener("click", e => {
      const t = e.target.closest("[data-np]");
      if (t) { tab = t.dataset.np; pick = 0; root.querySelectorAll("[data-np]").forEach(x => x.setAttribute("aria-pressed", String(x === t))); render(); }
      const pk = e.target.closest("[data-pick]"); if (pk) { pick = +pk.dataset.pick; render(); }
      if (e.target === root || e.target.closest("[data-np-x]")) root.remove();
      if (e.target.closest("[data-np-go]")) { root.remove(); toast(tab === "clone" ? "Clone en cours · le projet apparaît dans le sélecteur" : "Projet ajouté · skills, agents et objectifs détectés", { ms: 3500 }); }
    });
    root.addEventListener("keydown", e => { if (e.key === "Escape") root.remove(); });
    render();
    root.querySelector("input")?.focus();
  }

  // Logo « Horizon » : un t dont la barre est l'horizon, un soleil qui se lève (sarcelle quand un agent travaille).
  const MARK = {
    sym: `<svg class="sym" viewBox="0 0 32 32" aria-hidden="true"><path d="M13 5v17a4 4 0 0 0 4 4h4" fill="none" stroke="currentColor" stroke-width="3.4" stroke-linecap="round"/><path d="M5 13h22" stroke="currentColor" stroke-width="3.4" stroke-linecap="round"/><path class="sun" d="M20 13a4.5 4.5 0 0 1 9 0z"/></svg>`,
    hz: `<svg class="hz" viewBox="0 0 40 14" aria-hidden="true"><path d="M1 11h38" stroke="currentColor" stroke-width="2" stroke-linecap="round"/><path class="sun" d="M13 11a7 7 0 0 1 14 0z"/></svg>`,
  };
  function favicon(busy) {
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="7" fill="#09090b"/><path d="M13 5v17a4 4 0 0 0 4 4h4" fill="none" stroke="#fafafa" stroke-width="3.4" stroke-linecap="round"/><path d="M5 13h22" stroke="#fafafa" stroke-width="3.4" stroke-linecap="round"/><path d="M20 13a4.5 4.5 0 0 1 9 0z" fill="${busy ? "#2dd4bf" : "#fafafa"}"/></svg>`;
    let l = document.querySelector('link[rel="icon"]');
    if (!l) { l = document.createElement("link"); l.rel = "icon"; document.head.appendChild(l); }
    l.href = "data:image/svg+xml," + encodeURIComponent(svg);
  }

  function navHtml(cur, cp) {
    const inP = x => !cp || x === cp.id;
    const runs = D.sessions.filter(x => x.state === "run" && inP(x.repo)).length;
    const objs = D.objectives.filter(o => o.done < o.total && inP(o.project)).length;
    const tix = cp ? (cp.id === "tomorrow-code" ? 31 : cp.id === "sycode-v1" ? 6 : 9) : 46;
    const right = { today: '<span class="count" data-count></span>', objectifs: `<span class="nn">${objs}</span>`, tickets: `<span class="nn">${tix}</span>`, sessions: runs ? `<span class="rn">${runs}</span>` : "" };
    const link = (x, href, r = "") => `<a href="${href}" ${x.id === cur ? 'aria-current="page"' : ""} title="${x.name}">${icon(x.icon)}<span class="txt">${x.name}</span>${r}</a>`;
    let h = `<div class="nav-grp">Piloter</div>` + PILOT.map(x => link(x, x.href, right[x.id])).join("");
    if (!cp) {
      h += `<div class="nav-grp">Projets</div>` + D.projects.map(p => {
        const r = D.sessions.filter(x => x.repo === p.id && x.state === "run").length, a = D.sessions.filter(x => x.repo === p.id && x.state === "att").length;
        return `<a class="proj" href="#" data-proj="${p.id}" title="${p.id}"><span class="pdot ${p.color}"></span><span class="txt">${p.id}</span>${a ? '<span class="pa" title="t\'attend"></span>' : ""}${r ? `<span class="pr">${r}</span>` : MODE[p.id] ? `<span class="tg">${MODE[p.id]}</span>` : ""}</a>`;
      }).join("") + `<a class="add" href="#" data-add-project title="Nouveau projet">${icon("plus")}<span class="txt">Nouveau projet</span></a>`;
    } else {
      const ext = [...D.extensions.skills, ...D.extensions.agents].filter(x => x.scope === cp.id).length;
      const br = { projet: `<span class="nn">↑2</span>`, prs: PRS[cp.id] ? `<span class="nn">${PRS[cp.id]}</span>` : "", extensions: ext ? `<span class="nn">${ext}</span>` : "" };
      h += `<div class="nav-grp">Construire</div>` + BUILD.map(x => link(x, `${x.href}?p=${cp.id}`, br[x.id])).join("");
      h += `<div class="nav-grp">Projet</div>` + link({ ...EXPLORE[1], name: "Journal du projet" }, "historique.html") + link({ ...EXPLORE[2], name: "Réglages du projet" }, `reglages.html?s=${cp.id}`);
    }
    return h;
  }

  function shell() {
    const page = document.body.dataset.page;
    const cur = PARENT[page] || page;
    const cp = D.projects.find(p => p.id === scope);
    const hostOf = p => D.hosts.find(x => x.id === p.host) || D.hosts[0];
    const h = cp ? hostOf(cp) : D.hosts[0];
    const stat = list => { const r = list.filter(s => s.state === "run").length, a = list.filter(s => s.state === "att").length; return `<span class="st-n">${a ? `<span class="pa" title="${a} t'attendent"></span>` : ""}${r ? `<span class="pr" title="${r} agents au travail">${r}</span>` : ""}</span>`; };
    const busy = D.sessions.some(s => s.state === "run");
    favicon(busy);
    const content = [...document.body.childNodes].filter(n => !(n.nodeName === "SCRIPT"));

    const app = document.createElement("div");
    app.className = "app";
    app.innerHTML = `
      <nav class="rail" aria-label="Navigation principale">
        <div class="brand"><a class="logo ${busy ? "busy" : ""}" href="index.html" title="tmrw">${MARK.sym}<span class="word"><span class="txt">tmrw</span>${MARK.hz}</span></a></div>
        <button class="ctx" type="button" aria-haspopup="menu" aria-expanded="false" title="Changer de projet">
          ${cp ? `<span class="pdot ${cp.color}"></span>` : `<span class="dots">${D.projects.map(p => `<span class="pdot ${p.color}"></span>`).join("")}</span>`}
          <span class="name"><b>${cp ? cp.id : "Tous les projets"}</b><small>${cp ? `${hostOf(cp).name} · ${cp.branch}` : `${D.projects.length} projets · ${D.hosts.filter(x => x.online).length} hôtes`}</small></span>${icon("sel")}
        </button>
        <div class="ctx-menu" role="menu" hidden>
          <input class="ctx-q" type="text" placeholder="Projet…" aria-label="Filtrer les projets">
          <button role="menuitem" data-proj="" class="${cp ? "" : "on"}"><span class="dots">${D.projects.map(p => `<span class="pdot ${p.color}"></span>`).join("")}</span><span class="l"><b>Tous les projets</b></span>${stat(D.sessions)}${cp ? "" : icon("check")}</button>
          ${D.hosts.map(hh => {
            const ps = D.projects.filter(p => p.host === hh.id);
            return `<div class="ctx-h"><span class="dot ${hh.online ? "" : "off"}"></span>${hh.name}<small>${hh.detail}</small></div>`
              + (ps.map(p => `<button role="menuitem" data-proj="${p.id}" class="${cp?.id === p.id ? "on" : ""}" ${hh.online ? "" : "disabled"}><span class="pdot ${p.color}"></span><span class="l"><b>${p.id}</b><small>${p.path}</small></span>${p.github ? icon("github", "gh") : ""}${stat(D.sessions.filter(s => s.repo === p.id))}${cp?.id === p.id ? icon("check") : ""}<a class="ctx-open" href="projet.html?p=${p.id}" title="Ouvrir l'espace projet" data-ctx-open="${p.id}">${icon("folder")}</a></button>`).join("") || `<div class="ctx-empty">Aucun projet</div>`);
          }).join("")}
          <div class="ctx-foot"><button type="button" data-add-project>${icon("plus")}Nouveau projet</button><a href="securite.html#hotes">${icon("server")}Hôtes</a></div>
        </div>
        <div class="nav">${navHtml(cur, cp)}</div>
        <div class="rail-sys">${cp ? '<div class="nav-grp">Global</div>' : ""}${EXPLORE.filter(x => !cp || ["capacite", "systeme"].includes(x.id)).map(x => `<a href="${x.href}" ${x.id === cur ? 'aria-current="page"' : ""} title="${x.name}">${icon(x.icon)}<span class="txt">${x.name}</span></a>`).join("")}</div>
        <div class="rail-foot">
          <a class="btn primary" href="nouvelle.html" title="Nouvelle session (n)">${icon("plus")}<span class="txt">Nouvelle session</span></a>
          <div class="row-btns">
            <button class="btn" type="button" data-palette title="Palette (Ctrl-K)" style="flex:1">${icon("search")}<span class="txt">Rechercher</span><kbd class="kbd-hint">⌃K</kbd></button>
            <button class="btn icon" type="button" data-theme-cycle title="Thème">${icon("contrast")}</button>
          </div>
        </div>
      </nav>
      <div class="main">
        <div class="banner" id="banner" role="status" hidden></div>
      </div>`;
    const main = app.querySelector(".main");
    content.forEach(n => main.append(n));
    main.insertAdjacentHTML("beforeend", `
      <nav class="tabbar" aria-label="Navigation">
        <a class="tab" href="index.html" ${cur === "today" ? 'aria-current="page"' : ""}>${icon("dash")}Vue<span class="count" data-count></span></a>
        <a class="tab" href="sessions.html" ${cur === "sessions" ? 'aria-current="page"' : ""}>${icon("layers")}Sessions</a>
        <a class="tab new" href="nouvelle.html" ${page === "nouvelle" ? 'aria-current="page"' : ""}><span class="plus-box">${icon("plus")}</span>Lancer</a>
        <a class="tab" href="historique.html" ${cur === "journal" ? 'aria-current="page"' : ""}>${icon("history")}Journal</a>
        <button class="tab" type="button" data-palette style="border:0;background:none;font:inherit;font-size:11px">${icon("more")}Plus</button>
      </nav>`);
    document.body.prepend(app);
    document.body.insertAdjacentHTML("beforeend", `
      <div class="scrim" id="palette" hidden>
        <div class="palette" role="dialog" aria-label="Palette de commandes">
          <input type="text" placeholder="Aller à, lancer, chercher une session, changer de compte…" aria-label="Rechercher">
          <ul role="listbox"></ul>
          <div class="foot"><span><kbd>↑</kbd> <kbd>↓</kbd> naviguer</span><span><kbd>↵</kbd> ouvrir</span><span><kbd>Échap</kbd> fermer</span></div>
        </div>
      </div>
      <div class="toast" id="toast" role="status" hidden></div>`);

    setPending(pending());
    if (!h.online) setOffline(true, h.name);

    // Événements globaux
    const menu = app.querySelector(".ctx-menu"), ctxBtn = app.querySelector(".ctx");
    const toggleCtx = open => { menu.hidden = !open; ctxBtn.setAttribute("aria-expanded", String(open)); if (open) menu.querySelector(".ctx-q").focus(); };
    ctxBtn.addEventListener("click", e => { e.stopPropagation(); toggleCtx(menu.hidden); });
    menu.querySelector(".ctx-q").addEventListener("input", e => { const q = e.target.value.toLowerCase(); menu.querySelectorAll("[data-proj]").forEach(b => { b.hidden = !!q && !b.dataset.proj.includes(q); }); });
    document.addEventListener("click", e => {
      if (!e.target.closest(".ctx-menu")) toggleCtx(false);
      const co = e.target.closest("[data-ctx-open]");
      if (co) { e.preventDefault(); store.set("tmrw-proj", co.dataset.ctxOpen); location.href = co.href; return; }
      const pb = e.target.closest("[data-proj]");
      if (pb) { store.set("tmrw-proj", pb.dataset.proj); const u = new URL(location.href); u.searchParams.delete("p"); location.href = u.pathname.split("/").pop() + u.search; }
      if (e.target.closest("[data-add-project]")) { e.preventDefault(); toggleCtx(false); openNewProject(); }
      if (e.target.closest("[data-palette]")) openPalette();
      if (e.target.closest("[data-reconnect]")) { setOffline(false); toast("Reconnecté · 3 événements rattrapés"); }
      if (e.target.closest("[data-reconnect]") && ETAT !== "normal") { document.getElementById("banner").hidden = true; document.body.classList.remove("etat-erreur"); }
      if (e.target.closest("[data-diag]")) toast("database is locked · tmrw-store/src/journal.rs:214 · sauvegarde en cours depuis 14:31", { ms: 4000 });
      const oa = e.target.closest("[data-onb-add]"); if (oa) { oa.disabled = true; oa.innerHTML = icon("check") + oa.dataset.onbAdd; toast(`${oa.dataset.onbAdd} ajouté · GitHub détecté, ${oa.dataset.onbAdd === "tomorrow-code" ? "2 skills et 2 agents du dépôt" : "réglages du dépôt"} repris`); }
      const ea = e.target.closest("[data-empty-act]"); if (ea) { const r = ea.dataset.emptyAct; if (r === "Lancer une session") location.href = "nouvelle.html"; else if (r === "Appairer un appareil") location.href = "securite.html#pair"; else toast(r); }
      if (e.target.closest("[data-theme-cycle]")) {
        const next = THEMES[(THEMES.indexOf(store.get("tmrw-theme", "system")) + 1) % THEMES.length];
        store.set("tmrw-theme", next); applyTheme(next); toast(`Thème : ${THEME_NAMES[next]}`, { ms: 1500 });
      }
      const raw = e.target.closest(".raw-toggle");
      if (raw) { const r = raw.nextElementSibling; r.hidden = !r.hidden; raw.textContent = r.hidden ? "voir le brut" : "masquer le brut"; }
      if (e.target.id === "palette") closePalette();
      const opt = e.target.closest(".palette li.opt");
      if (opt) { closePalette(); palList[+opt.dataset.i].run(); }
    });
    const pinput = document.querySelector(".palette input");
    pinput.addEventListener("input", () => { palSel = 0; renderPalette(pinput.value); });
    pinput.addEventListener("keydown", e => {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); palSel = (palSel + (e.key === "ArrowDown" ? 1 : -1) + palList.length) % palList.length; renderPalette(pinput.value); }
      if (e.key === "Enter" && palList[palSel]) { closePalette(); palList[palSel].run(); }
    });
    let gPressed = false;
    document.addEventListener("keydown", e => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") { e.preventDefault(); openPalette(); return; }
      if (e.key === "Escape") { closePalette(); menu.hidden = true; }
      if (e.target.closest("input, textarea, select, [contenteditable]")) return;
      if (gPressed) { const p = ALL.find(x => x.key === e.key); gPressed = false; if (p) location.href = p.href; return; }
      if (e.key === "g") { gPressed = true; setTimeout(() => gPressed = false, 800); }
      if (e.key === "n") location.href = "nouvelle.html";
    });
  }

  window.TMRW = { favicon, icon, toast, store, pending, setPending, D, scope: scope || null, openNewProject };
  document.addEventListener("DOMContentLoaded", () => { shell(); applyEtat(document.body.dataset.page); });
})();
