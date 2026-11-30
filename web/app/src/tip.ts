const esc = (s: string) =>
  s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");

/** HTML of a tooltip: a bold title and label / value rows. Every value is escaped. */
export function tip(title: string, rows: [string, string][] = []): string {
  return `<b>${esc(title)}</b>${rows.map(([a, b]) => `<div class='row'><span>${esc(a)}</span><span>${esc(b)}</span></div>`).join("")}`;
}

let el: HTMLDivElement | undefined;

export function showTip(html: string, x: number, y: number): void {
  if (!el) {
    el = document.createElement("div");
    el.className = "tip";
    el.hidden = true;
    document.body.append(el);
  }
  el.innerHTML = html;
  el.hidden = false;
  const r = el.getBoundingClientRect();
  el.style.left = `${Math.min(innerWidth - r.width - 8, Math.max(8, x + 12))}px`;
  el.style.top = `${y - r.height - 12 < 8 ? y + 16 : y - r.height - 12}px`;
}

export const hideTip = () => {
  if (el) el.hidden = true;
};

/** Any element carrying `data-tip` (HTML built with `tip()`) shows a tooltip under the pointer. */
export function installTips(): void {
  document.addEventListener("pointermove", (e) => {
    const target = (e.target as Element | null)?.closest?.("[data-tip]");
    if (target) showTip(target.getAttribute("data-tip") ?? "", e.clientX, e.clientY);
    else hideTip();
  });
  document.addEventListener("pointerleave", hideTip);
}
