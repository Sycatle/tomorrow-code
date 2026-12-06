// Service worker écrit à la main. Les marqueurs de version et de liste de fichiers sont remplacés au build (vite.config.ts).
const VERSION = "__VERSION__";
const SHELL = `shell-${VERSION}`;
const DATA = "data";
const PRECACHE = __PRECACHE__;

self.addEventListener("install", (event) => {
  event.waitUntil(caches.open(SHELL).then((cache) => cache.addAll(PRECACHE)));
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(keys.filter((k) => k.startsWith("shell-") && k !== SHELL).map((k) => caches.delete(k))),
      )
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (event) => {
  const { request } = event;
  const url = new URL(request.url);
  if (request.method !== "GET" || url.origin !== location.origin) return;
  // Streams and commands are never cached.
  if (
    url.pathname === "/api/events" ||
    url.pathname === "/api/session/events" ||
    url.pathname === "/api/commands"
  )
    return;
  // Last snapshot: network first, kept for the offline state.
  if (url.pathname === "/api/snapshot" || url.pathname === "/api/session") {
    event.respondWith(
      fetch(request)
        .then((res) => {
          const copy = res.clone();
          void caches.open(DATA).then((c) => c.put(request.url, copy));
          return res;
        })
        .catch(() => caches.match(request.url).then((hit) => hit ?? Response.error())),
    );
    return;
  }
  // Pages: the shell, network first so a new version arrives at the next launch.
  if (request.mode === "navigate") {
    event.respondWith(fetch(request).catch(() => caches.match("/")));
    return;
  }
  // Hashed assets, fonts, icons: cache first.
  event.respondWith(caches.match(request).then((hit) => hit ?? fetch(request)));
});

// Web Push: the code of src/sw/push.ts, inlined at build.
__PUSH__;

self.addEventListener("push", (event) => {
  const data = event.data?.json();
  if (!data) return;
  const shown = notificationOf(data, self.navigator.language);
  event.waitUntil(self.registration.showNotification(shown.title, shown.options));
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const open = async (url) => {
    const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
    const tab = windows.find((w) => new URL(w.url).origin === location.origin);
    if (tab) return tab.navigate(url).then((w) => (w ?? tab).focus());
    return self.clients.openWindow(url);
  };
  event.waitUntil(onNotificationClick(event.action, event.notification.data, { fetch, open }));
});
