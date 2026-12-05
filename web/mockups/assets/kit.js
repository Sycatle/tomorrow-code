// Composants partagés : infobulle, sparkline, compteurs animés, texte qui s'écrit, champ de saisie (composer).
(() => {
  const T = window.TMRW;
  const { icon, toast } = T;
  const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;

  // ---------- Infobulle : tout élément [data-tip] (HTML autorisé) ----------
  let tip;
  function showTip(html, x, y) {
    if (!tip) { tip = document.createElement("div"); tip.className = "tip"; tip.hidden = true; document.body.append(tip); }
    tip.innerHTML = html; tip.hidden = false;
    const r = tip.getBoundingClientRect();
    const left = Math.min(innerWidth - r.width - 8, Math.max(8, x + 12));
    const top = y - r.height - 12 < 8 ? y + 16 : y - r.height - 12;
    tip.style.left = left + "px"; tip.style.top = top + "px";
  }
  const hideTip = () => { if (tip) tip.hidden = true; };
  document.addEventListener("pointermove", e => {
    const t = e.target.closest?.("[data-tip]");
    if (t) showTip(t.dataset.tip, e.clientX, e.clientY);
    else if (tip && !e.target.closest?.("[data-tip-manual]")) hideTip();
  });
  document.addEventListener("pointerleave", hideTip);

  // ---------- Sparkline ----------
  function spark(values, { w = 56, h = 16, label = "" } = {}) {
    const max = Math.max(...values, 1), n = values.length - 1;
    const pts = values.map((v, i) => `${(i / n * w).toFixed(1)},${(h - v / max * (h - 2) - 1).toFixed(1)}`).join(" ");
    const last = pts.split(" ").pop().split(",");
    return `<svg class="spark" viewBox="0 0 ${w} ${h}" role="img" aria-label="${label}"><polyline points="${pts}"/><circle cx="${last[0]}" cy="${last[1]}" r="1.8"/></svg>`;
  }

  // ---------- Compteur animé ----------
  function countTo(el, to, fmt = v => v.toFixed(0), ms = 600) {
    const from = parseFloat(el.dataset.v ?? to);
    el.dataset.v = to;
    if (reduced || from === to) { el.textContent = fmt(to); return; }
    const t0 = performance.now();
    const step = now => {
      const k = Math.min(1, (now - t0) / ms), e = 1 - Math.pow(1 - k, 3);
      el.textContent = fmt(from + (to - from) * e);
      if (k < 1) requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  }

  // ---------- Texte qui s'écrit (garde le HTML intérieur) ----------
  function typeInto(el, cps = 90) {
    if (reduced) return Promise.resolve();
    const nodes = [];
    const walk = n => n.childNodes.forEach(c => c.nodeType === 3 ? nodes.push([c, c.textContent]) : walk(c));
    walk(el);
    nodes.forEach(([n]) => { n.textContent = ""; });
    el.classList.add("caret");
    return new Promise(res => {
      let i = 0, j = 0;
      const tick = () => {
        for (let k = 0; k < 3 && i < nodes.length; k++) {
          const [n, full] = nodes[i];
          n.textContent = full.slice(0, ++j);
          if (j >= full.length) { i++; j = 0; }
        }
        if (i < nodes.length) setTimeout(tick, 3000 / cps); else { el.classList.remove("caret"); res(); }
      };
      tick();
    });
  }

  // Marque un changement d'état (petite impulsion sur la pastille).
  function pulse(el) { if (!el || reduced) return; el.classList.remove("changed"); void el.offsetWidth; el.classList.add("changed"); }

  // ---------- Composer ----------
  const FILES = [
    { v: "crates/tmrw-provider/src/gemini/wire.rs", k: "fichier" },
    { v: "crates/tmrw-provider/src/gemini/mod.rs", k: "fichier" },
    { v: "crates/tmrw-provider/tests/gemini.rs", k: "fichier" },
    { v: "crates/tmrw-core/src/agent.rs", k: "fichier" },
    { v: "crates/tmrw-store/src/writer.rs", k: "fichier" },
    { v: "crates/tmrw-context/", k: "dossier" },
    { v: "docs/internal/decisions.md", k: "fichier" },
    { v: "bench/perf.sh", k: "fichier" },
    { v: "SseDecoder::decode", k: "symbole" },
    { v: "JournalService", k: "symbole" },
  ];
  const COMMANDS = [
    { v: "/review", k: "revue du diff courant" },
    { v: "/plan", k: "proposer un plan avant d'agir" },
    { v: "/compact", k: "compacter le contexte" },
    { v: "/model", k: "changer de modèle" },
    { v: "/bench", k: "lancer bench/perf.sh" },
    { v: "/ship", k: "skill : commits, push et PR" },
    { v: "/pr", k: "skill : pousser et ouvrir la PR" },
    { v: "/clear", k: "repartir d'un contexte vide" },
  ];

  /**
   * opts: { placeholder, pills: [{ id, icon, title, options: [{ label, note }], value }],
   *         more: [{ id, title, options: [...], value }], sendModes, onSubmit(text, files, state) }
   */
  function composer(mount, opts) {
    const state = {};
    [...(opts.pills || []), ...(opts.more || [])].forEach(p => { state[p.id] = p.value || 0; });
    let files = [];
    mount.innerHTML = `
      <form class="cmp" novalidate>
        <div class="cmp-att" hidden></div>
        <textarea rows="${opts.rows || 2}" placeholder="${opts.placeholder}" aria-label="Message"></textarea>
        <div class="cmp-rec" hidden><span class="dot"></span><span class="wave">${"<i></i>".repeat(14)}</span><span class="num">0:00</span><span class="muted">Écoute… clique sur le micro pour arrêter</span></div>
        <div class="cmp-bar">
          <button class="ib" type="button" data-attach title="Joindre un fichier ou une image">${icon("clip")}</button>
          <input type="file" multiple hidden>
          ${(opts.pills || []).map(p => `<button class="pill" type="button" data-pill="${p.id}" title="${p.title}">${icon(p.icon)}<span></span>${icon("down", "chev")}</button>`).join("")}
          ${opts.more ? `<button class="pill pill-more" type="button" data-more title="Modèle, effort, permissions">${icon("more")}</button>` : ""}
          <span class="sp"></span>
          ${opts.sendModes ? `<div class="seg sm" role="group" aria-label="Envoi"><button type="button" aria-pressed="true" data-send="steer">Réorienter</button><button type="button" aria-pressed="false" data-send="queue">En file</button></div>` : ""}
          <button class="ib" type="button" data-mic title="Dictée vocale">${icon("mic")}</button>
          <button class="btn primary icon send" type="submit" title="Envoyer (Entrée)">${icon("up")}</button>
        </div>
        <div class="cmp-pop" role="listbox" hidden></div>
        <div class="cmp-drop" hidden>Dépose ici : images, logs, fichiers</div>
      </form>`;
    const form = mount.querySelector("form");
    const ta = form.querySelector("textarea");
    // Mode replié : une ligne au repos, s'ouvre au focus (pastilles, pièce jointe, dictée).
    if (opts.compact) {
      form.classList.add("compact", "below");
      ta.insertAdjacentHTML("beforebegin", `<svg class="i cmp-lead" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 18 6-6-6-6"/></svg><kbd class="cmp-k">/</kbd>`);
      const shut = () => { if (!ta.value.trim() && !files.length && pop.hidden && !form.contains(document.activeElement)) form.classList.remove("open"); };
      form.addEventListener("focusin", () => form.classList.add("open"));
      form.addEventListener("focusout", () => setTimeout(shut, 150));
      document.addEventListener("mousedown", e => { if (!form.contains(e.target)) setTimeout(shut, 0); });
    }
    const pop = form.querySelector(".cmp-pop");
    const att = form.querySelector(".cmp-att");
    const allPills = [...(opts.pills || []), ...(opts.more || [])];

    const label = p => p.options[state[p.id]].label;
    function paintPills() {
      (opts.pills || []).forEach(p => {
        const b = form.querySelector(`[data-pill="${p.id}"]`), o = p.options[state[p.id]];
        b.querySelector("span").textContent = label(p);
        b.querySelector("svg").outerHTML = icon(o?.icon || p.icon);
      });
    }
    paintPills();

    // Popover commun (pastilles et autocomplétion)
    let popItems = [], popSel = 0, popPick = null;
    function openPop(items, onPick, anchor) {
      popItems = items; popSel = items.findIndex(i => i.active); if (popSel < 0) popSel = 0; popPick = onPick;
      renderPop();
      pop.hidden = false;
      const fr = form.getBoundingClientRect(), ar = (anchor || ta).getBoundingClientRect();
      pop.style.left = Math.max(0, Math.min(ar.left - fr.left, fr.width - 280)) + "px";
    }
    function renderPop() {
      let html = "", grp = null;
      popItems.forEach((it, i) => {
        if (it.grp && it.grp !== grp) { grp = it.grp; html += `<div class="grp">${grp}</div>`; }
        html += `<div class="opt" role="option" data-i="${i}" aria-selected="${i === popSel}">${it.icon ? icon(it.icon) : ""}<span class="l">${it.label}</span>${it.note ? `<small>${it.note}</small>` : ""}${it.active ? icon("check", "ck") : ""}</div>`;
      });
      pop.innerHTML = html || `<div class="grp">Aucun résultat</div>`;
      pop.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" });
    }
    const closePop = () => { pop.hidden = true; popPick = null; };
    pop.addEventListener("mousedown", e => {
      const o = e.target.closest(".opt"); if (!o) return;
      e.preventDefault(); const it = popItems[+o.dataset.i]; const pick = popPick; closePop(); pick(it);
    });

    form.addEventListener("click", e => {
      const pb = e.target.closest("[data-pill]");
      if (pb) {
        const p = allPills.find(x => x.id === pb.dataset.pill);
        if (!pop.hidden && pop.dataset.for === p.id) { closePop(); return; }
        pop.dataset.for = p.id;
        openPop(p.options.map((o, i) => ({ ...o, i, active: i === state[p.id] })), it => {
          state[p.id] = it.i; paintPills(); opts.onChange?.(p.id, it, state);
        }, pb);
        return;
      }
      if (e.target.closest("[data-more]")) {
        if (!pop.hidden && pop.dataset.for === "more") { closePop(); return; }
        pop.dataset.for = "more";
        const items = opts.more.flatMap(p => p.options.map((o, i) => ({ ...o, grp: p.title, pid: p.id, i, active: i === state[p.id] })));
        openPop(items, it => { state[it.pid] = it.i; opts.onChange?.(it.pid, it, state); toast(`${opts.more.find(m => m.id === it.pid).title} : ${it.label}`, { ms: 1800 }); }, e.target.closest("[data-more]"));
        return;
      }
      if (e.target.closest("[data-attach]")) form.querySelector("input[type=file]").click();
      if (e.target.closest("[data-mic]")) toggleMic();
      const sb = e.target.closest("[data-send]");
      if (sb) { state.send = sb.dataset.send; form.querySelectorAll("[data-send]").forEach(x => x.setAttribute("aria-pressed", String(x === sb))); }
      const rm = e.target.closest("[data-rm]");
      if (rm) { files.splice(+rm.dataset.rm, 1); paintFiles(); }
    });
    document.addEventListener("mousedown", e => { if (!form.contains(e.target)) closePop(); });

    // Autocomplétion @ et /
    function token() {
      const before = ta.value.slice(0, ta.selectionStart);
      const m = before.match(/(^|\s)([@/])([^\s]*)$/);
      return m ? { sigil: m[2], q: m[3], start: before.length - m[3].length - 1 } : null;
    }
    function autocomplete() {
      const t = token();
      if (!t || (t.sigil === "/" && t.start !== 0 && ta.value[t.start - 1] !== "\n" && ta.value.slice(0, t.start).trim() !== "")) { if (pop.dataset.for === "ac") closePop(); return; }
      const q = t.q.toLowerCase();
      // Skills et agents selon le contexte : utilisateur, plugins, et le projet courant (ou tous en vue globale).
      const X = window.TMRW.D.extensions, sc = opts.scope ? opts.scope() : window.TMRW.scope;
      const inCtx = x => x.scope === "user" || x.scope.startsWith("plugin:") || !sc || x.scope === sc;
      const where = x => x.scope === "user" ? "toi" : x.scope.startsWith("plugin:") ? "plugin" : x.scope;
      const src = t.sigil === "@"
        ? [...X.agents.filter(x => inCtx(x) && x.name.includes(q)).map(x => ({ grp: "Agents", label: "@" + x.name, note: where(x), icon: "bot", ins: "@" + x.name })),
           ...FILES.filter(f => f.v.toLowerCase().includes(q)).map(f => ({ grp: "Fichiers", label: f.v, note: f.k, icon: f.k === "symbole" ? "code" : f.k === "dossier" ? "folder" : "file", ins: "@" + f.v }))]
        : [...X.skills.filter(x => inCtx(x) && x.name.includes(q)).map(x => ({ grp: "Skills", label: "/" + x.name, note: where(x), icon: "zap", ins: "/" + x.name })),
           ...COMMANDS.filter(c => c.v.includes(q) && !X.skills.some(x => "/" + x.name === c.v)).map(c => ({ grp: "Commandes", label: c.v, note: c.k, icon: "slash", ins: c.v }))];
      pop.dataset.for = "ac";
      if (!src.length) { closePop(); return; }
      openPop(src, it => {
        const tk = token(); if (!tk) return;
        ta.value = ta.value.slice(0, tk.start) + it.ins + " " + ta.value.slice(ta.selectionStart);
        const pos = tk.start + it.ins.length + 1; ta.focus(); ta.setSelectionRange(pos, pos); grow();
      }, ta);
    }
    const grow = () => { ta.style.height = "auto"; ta.style.height = Math.min(ta.scrollHeight, 240) + "px"; };
    ta.addEventListener("input", () => { grow(); autocomplete(); });
    ta.addEventListener("keydown", e => {
      if (!pop.hidden && popItems.length) {
        if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); popSel = (popSel + (e.key === "ArrowDown" ? 1 : -1) + popItems.length) % popItems.length; renderPop(); return; }
        if (e.key === "Enter" || e.key === "Tab") { e.preventDefault(); const it = popItems[popSel], pick = popPick; closePop(); pick(it); return; }
        if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); closePop(); return; }
      }
      if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); form.requestSubmit(); }
    });

    // Pièces jointes : bouton, glisser-déposer, coller
    function addFiles(list) {
      [...list].forEach(f => files.push({ name: f.name || "capture.png", size: f.size, url: f.type?.startsWith("image/") ? URL.createObjectURL(f) : null }));
      paintFiles();
    }
    function paintFiles() {
      att.hidden = !files.length;
      att.innerHTML = files.map((f, i) => `<span class="atch">${f.url ? `<img src="${f.url}" alt="">` : `<span class="att-ico">${icon("file")}</span>`}<span class="att-name"><b>${f.name}</b><small>${f.size > 1024 ? Math.round(f.size / 1024) + " Ko" : f.size + " o"}</small></span><button type="button" data-rm="${i}" title="Retirer">${icon("x")}</button></span>`).join("");
    }
    form.querySelector("input[type=file]").addEventListener("change", e => { addFiles(e.target.files); e.target.value = ""; });
    const drop = form.querySelector(".cmp-drop");
    form.addEventListener("dragover", e => { e.preventDefault(); form.classList.add("drag"); drop.hidden = false; });
    form.addEventListener("dragleave", e => { if (!form.contains(e.relatedTarget)) { form.classList.remove("drag"); drop.hidden = true; } });
    form.addEventListener("drop", e => { e.preventDefault(); form.classList.remove("drag"); drop.hidden = true; addFiles(e.dataTransfer.files); });
    ta.addEventListener("paste", e => { const fl = e.clipboardData?.files; if (fl && fl.length) { e.preventDefault(); addFiles(fl); } });

    // Dictée simulée
    let rec = null;
    function toggleMic() {
      const box = form.querySelector(".cmp-rec"), mic = form.querySelector("[data-mic]");
      if (rec) {
        clearInterval(rec.t); rec = null; box.hidden = true; mic.classList.remove("on");
        const said = opts.dictation || "vérifie aussi le cas où le chunk coupe un caractère UTF-8, puis lance clippy";
        ta.value = (ta.value ? ta.value.trimEnd() + " " : "") + said; grow(); ta.focus();
        return;
      }
      let s = 0; box.hidden = false; mic.classList.add("on");
      rec = { t: setInterval(() => { s++; box.querySelector(".num").textContent = `0:${String(s).padStart(2, "0")}`; if (s >= 6) toggleMic(); }, 1000) };
    }

    form.addEventListener("submit", e => {
      e.preventDefault();
      const text = ta.value.trim();
      if (!text && !files.length) { ta.focus(); return; }
      const sent = files; files = []; paintFiles();
      ta.value = ""; grow(); closePop();
      opts.onSubmit?.(text, sent, { ...state });
    });

    return { form, textarea: ta, state, refresh: paintPills, setPlaceholder: p => { ta.placeholder = p; }, focus: () => ta.focus() };
  }

  Object.assign(T, { spark, countTo, typeInto, pulse, composer, showTip, hideTip, reduced });
})();
