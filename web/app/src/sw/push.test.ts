import { describe, expect, it, vi } from "vitest";
import { answerOf, notificationOf, onNotificationClick, type PushData } from "./push";

const permission: PushData = {
  kind: "permission",
  title: "tmrw",
  session: "s1",
  decision: "s1/p1",
  recommended: false,
};
const question: PushData = { kind: "question", title: "tmrw", decision: "inbox/7", recommended: true };

function deps(ok = true) {
  return {
    fetch: vi.fn(async (_url: string, _init: RequestInit) => ({ ok })),
    open: vi.fn(async (_url: string) => undefined),
  };
}

describe("push notification", () => {
  it("offers approve and deny for a permission, the recommendation for a question", () => {
    expect(notificationOf(permission, "fr-FR").options.actions.map((a) => a.title)).toEqual([
      "Approuver",
      "Refuser",
    ]);
    expect(notificationOf(question, "en").options.actions.map((a) => a.action)).toEqual(["recommend"]);
    expect(notificationOf({ ...question, recommended: false }, "en").options.actions).toEqual([]);
    expect(notificationOf({ kind: "failure", title: "app", recommended: false }, "en").title).toBe("Failure");
  });

  it("answers a permission without opening the app", async () => {
    const d = deps();
    await onNotificationClick("deny", permission, d);
    expect(d.fetch).toHaveBeenCalledOnce();
    const [url, init] = d.fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/api/commands");
    expect(init.credentials).toBe("same-origin");
    expect(JSON.parse(init.body as string)).toEqual({
      cmd: "resolve_decision",
      id: "s1/p1",
      choice: "deny",
      note: null,
      edited: null,
    });
    expect(d.open).not.toHaveBeenCalled();
    expect(answerOf("approve", permission)?.choice).toBeNull();
    expect(answerOf("recommend", question)?.choice).toBeNull();
  });

  it("opens the session on a click elsewhere, or when the answer fails", async () => {
    const d = deps();
    await onNotificationClick("", permission, d);
    expect(d.fetch).not.toHaveBeenCalled();
    expect(d.open).toHaveBeenCalledWith("/session?s=s1");
    const failing = deps(false);
    await onNotificationClick("recommend", question, failing);
    expect(failing.open).toHaveBeenCalledWith("/");
  });
});
