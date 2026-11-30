export function setFavicon(busy: boolean): void {
  const sun = busy ? "#2dd4bf" : "#fafafa";
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="7" fill="#09090b"/><path d="M13 5v17a4 4 0 0 0 4 4h4" fill="none" stroke="#fafafa" stroke-width="3.4" stroke-linecap="round"/><path d="M5 13h22" stroke="#fafafa" stroke-width="3.4" stroke-linecap="round"/><path d="M20 13a4.5 4.5 0 0 1 9 0z" fill="${sun}"/></svg>`;
  let link = document.querySelector<HTMLLinkElement>('link[rel="icon"]');
  if (!link) {
    link = document.createElement("link");
    link.rel = "icon";
    document.head.appendChild(link);
  }
  link.href = `data:image/svg+xml,${encodeURIComponent(svg)}`;
}
