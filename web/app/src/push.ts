// Web Push on this device: the permission, asked only on a gesture of the person, and the subscription to the daemon.

const OFFER = "tmrw.push.offer";

export const pushSupported = (): boolean =>
  "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;

/** Whether the offer made after pairing still waits for an answer. */
export function pushOffered(): boolean {
  try {
    return pushSupported() && Notification.permission === "default" && localStorage.getItem(OFFER) === "1";
  } catch {
    return false;
  }
}

/** Pairing just happened: the next page offers the notifications, with why. */
export function offerPush(): void {
  try {
    localStorage.setItem(OFFER, "1");
  } catch {}
}

export function dismissPushOffer(): void {
  try {
    localStorage.removeItem(OFFER);
  } catch {}
}

function keyBytes(base64url: string): Uint8Array<ArrayBuffer> {
  const text = atob(base64url.replace(/-/g, "+").replace(/_/g, "/"));
  const bytes = new Uint8Array(new ArrayBuffer(text.length));
  for (let i = 0; i < text.length; i++) bytes[i] = text.charCodeAt(i);
  return bytes;
}

/** Asks the permission and subscribes this device; call it from a click. */
export async function enablePush(): Promise<boolean> {
  dismissPushOffer();
  if (!pushSupported() || (await Notification.requestPermission()) !== "granted") return false;
  try {
    const res = await fetch("/api/push");
    if (!res.ok) return false;
    const { key } = (await res.json()) as { key: string };
    const registration = await navigator.serviceWorker.ready;
    const subscription =
      (await registration.pushManager.getSubscription()) ??
      (await registration.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: keyBytes(key),
      }));
    const saved = await fetch("/api/push/subscribe", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(subscription.toJSON()),
    });
    return saved.ok;
  } catch {
    return false;
  }
}

export async function disablePush(): Promise<void> {
  try {
    const registration = await navigator.serviceWorker.ready;
    await (await registration.pushManager.getSubscription())?.unsubscribe();
  } catch {}
  await fetch("/api/push/unsubscribe", { method: "POST" }).catch(() => null);
}

export async function testPush(): Promise<boolean> {
  const res = await fetch("/api/push/test", { method: "POST" }).catch(() => null);
  return res?.ok ?? false;
}
