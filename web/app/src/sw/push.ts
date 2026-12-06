// What the service worker does with a Web Push of the daemon: the notification it shows, and what an action of
// that notification sends. Inlined into `sw.js` at build (vite.config.ts), tested on its own.

export type PushKind = "question" | "permission" | "progress" | "failure" | "batch" | "test";

/** The decrypted payload: a short title (the project), never code nor secret. */
export type PushData = {
  kind: PushKind;
  title: string;
  session?: string;
  decision?: string;
  recommended: boolean;
};

const LABELS = {
  fr: {
    question: "Une question t'attend",
    permission: "Une permission t'attend",
    progress: "Point d'avancement",
    failure: "Échec",
    batch: "Lot terminé",
    test: "Notifications actives",
    approve: "Approuver",
    deny: "Refuser",
    recommend: "Recommandation",
  },
  en: {
    question: "A question waits for you",
    permission: "A permission waits for you",
    progress: "Progress",
    failure: "Failure",
    batch: "Batch done",
    test: "Notifications on",
    approve: "Approve",
    deny: "Deny",
    recommend: "Recommendation",
  },
};

export type Shown = {
  title: string;
  options: {
    body: string;
    tag: string;
    data: PushData;
    actions: { action: string; title: string }[];
    requireInteraction: boolean;
  };
};

/** The notification of `data`, in the language of the device. */
export function notificationOf(data: PushData, lang: string): Shown {
  const l = lang.toLowerCase().startsWith("fr") ? LABELS.fr : LABELS.en;
  const actions =
    data.kind === "permission" && data.decision
      ? [
          { action: "approve", title: l.approve },
          { action: "deny", title: l.deny },
        ]
      : data.kind === "question" && data.decision && data.recommended
        ? [{ action: "recommend", title: l.recommend }]
        : [];
  return {
    title: l[data.kind] ?? data.kind,
    options: {
      body: data.title,
      tag: data.decision ?? `${data.kind}:${data.session ?? ""}`,
      data,
      actions,
      requireInteraction: data.kind === "question" || data.kind === "permission",
    },
  };
}

/** What a click opens: the session, else the Vue. */
export const urlOf = (data: PushData): string =>
  data.session ? `/session?s=${encodeURIComponent(data.session)}` : "/";

/** The command an action sends; `null` for a click on the body. */
export function answerOf(action: string, data: PushData) {
  if (!data.decision) return null;
  const choice =
    data.kind === "permission" && action === "approve"
      ? null
      : data.kind === "permission" && action === "deny"
        ? "deny"
        : data.kind === "question" && action === "recommend"
          ? null
          : undefined;
  if (choice === undefined) return null;
  return { cmd: "resolve_decision", id: data.decision, choice, note: null, edited: null };
}

export type ClickDeps = {
  fetch: (url: string, init: RequestInit) => Promise<{ ok: boolean }>;
  open: (url: string) => Promise<unknown>;
};

/** An action answers the daemon with the cookie of the device, without opening the app; it opens the session only
 * when the answer fails. A click elsewhere opens the session. */
export async function onNotificationClick(action: string, data: PushData, deps: ClickDeps): Promise<void> {
  const answer = answerOf(action, data);
  if (answer) {
    const res = await deps
      .fetch("/api/commands", {
        method: "POST",
        credentials: "same-origin",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(answer),
      })
      .catch(() => ({ ok: false }));
    if (res.ok) return;
  }
  await deps.open(urlOf(data));
}
