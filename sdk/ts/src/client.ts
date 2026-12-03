import type { paths } from "./schema"

type Json<T> = T extends { content: { "application/json": infer B } } ? B : unknown
type Body<P extends keyof paths, M extends keyof paths[P]> = paths[P][M] extends {
  requestBody: infer R
}
  ? Json<R>
  : never

export interface ClientOptions {
  baseUrl: string
  /** Bearer token of `tmrw web pair --token <name>`; defaults to `TMRW_TOKEN`. */
  token?: string
  fetch?: typeof fetch
}

export interface ModelEntry {
  id: string
  default: boolean
}

export interface TmrwEvent {
  /** Id to resume from (`since`). */
  id: string
  data: unknown
}

export class TmrwError extends Error {
  constructor(
    readonly status: number,
    readonly path: string,
  ) {
    super(`tmrw ${path}: HTTP ${status}`)
  }
}

export function createTmrwClient(options: ClientOptions) {
  const base = options.baseUrl.replace(/\/$/, "")
  const token = options.token ?? process.env.TMRW_TOKEN
  const doFetch = options.fetch ?? fetch
  const headers = (extra?: Record<string, string>) => ({
    ...(token ? { authorization: `Bearer ${token}` } : {}),
    ...extra,
  })

  async function send(method: string, path: string, body?: unknown): Promise<Response> {
    const res = await doFetch(`${base}/api/v1${path}`, {
      method,
      headers: headers(body === undefined ? {} : { "content-type": "application/json" }),
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    if (!res.ok) throw new TmrwError(res.status, path)
    return res
  }
  async function call<T = unknown>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await send(method, path, body)
    const text = await res.text()
    return (text ? JSON.parse(text) : undefined) as T
  }
  const get = <T = unknown>(path: string) => call<T>("GET", path)
  const post = <T = unknown>(path: string, body: unknown = {}) => call<T>("POST", path, body)
  const query = (params: Record<string, string | number | undefined>) => {
    const q = new URLSearchParams()
    for (const [k, v] of Object.entries(params)) if (v !== undefined) q.set(k, String(v))
    return q.size ? `?${q}` : ""
  }
  const enc = encodeURIComponent
  const s = (id: string) => `/sessions/${enc(id)}`

  async function* subscribe(path: string, since?: number, signal?: AbortSignal): AsyncGenerator<TmrwEvent> {
    const res = await doFetch(`${base}/api/v1${path}${query({ since })}`, {
      headers: headers({ accept: "text/event-stream" }),
      signal,
    })
    if (!res.ok || !res.body) throw new TmrwError(res.status, path)
    const decoder = new TextDecoder()
    let buffer = ""
    for await (const chunk of res.body as unknown as AsyncIterable<Uint8Array>) {
      buffer += decoder.decode(chunk, { stream: true })
      let end: number
      while ((end = buffer.indexOf("\n\n")) >= 0) {
        const frame = buffer.slice(0, end)
        buffer = buffer.slice(end + 2)
        let id = ""
        const data: string[] = []
        for (const line of frame.split("\n")) {
          if (line.startsWith("id:")) id = line.slice(3).trim()
          else if (line.startsWith("data:")) data.push(line.slice(5).trimStart())
        }
        if (data.length) yield { id, data: JSON.parse(data.join("\n")) }
      }
    }
  }

  return {
    health: () => get("/health"),
    session: {
      list: () => get("/sessions"),
      create: (body: Body<"/api/v1/sessions", "post">) => post("/sessions", body),
      get: (id: string) => get(s(id)),
      delete: (id: string) => call("DELETE", s(id)),
      messages: (id: string) => get(`${s(id)}/messages`),
      prompt: (id: string, text: string) => post(`${s(id)}/prompt`, { text }),
      promptAsync: (id: string, text: string) => post(`${s(id)}/prompt_async`, { text }),
      abort: (id: string) => post(`${s(id)}/abort`),
      fork: (id: string, task: string) => post(`${s(id)}/fork`, { task }),
      children: (id: string) => get(`${s(id)}/children`),
      diff: (id: string) => get(`${s(id)}/diff`),
      todo: (id: string) => get(`${s(id)}/todo`),
      revert: (id: string, body: Body<"/api/v1/sessions/{id}/revert", "post">) => post(`${s(id)}/revert`, body),
      unrevert: (id: string) => post(`${s(id)}/unrevert`),
      summarize: (id: string, body: Body<"/api/v1/sessions/{id}/summarize", "post"> = {} as never) =>
        post(`${s(id)}/summarize`, body),
      command: (id: string, body: Body<"/api/v1/sessions/{id}/command", "post">) => post(`${s(id)}/command`, body),
      shell: (id: string, body: Body<"/api/v1/sessions/{id}/shell", "post">) => post(`${s(id)}/shell`, body),
      model: (id: string, body: Body<"/api/v1/sessions/{id}/model", "post">) => post(`${s(id)}/model`, body),
      effort: (id: string, body: Body<"/api/v1/sessions/{id}/effort", "post">) => post(`${s(id)}/effort`, body),
      mode: (id: string, body: Body<"/api/v1/sessions/{id}/mode", "post">) => post(`${s(id)}/mode`, body),
      permissions: (id: string) => get<unknown[]>(`${s(id)}/permissions`),
      /** `answer` is a core Answer: `{type: "allow"}`, ... */
      reply: (id: string, request: string, answer: { type: string; [k: string]: unknown }) =>
        post(`${s(id)}/permissions/${enc(request)}/reply`, answer),
      reject: (id: string, request: string, body: Body<"/api/v1/sessions/{id}/permissions/{request}/reject", "post">) =>
        post(`${s(id)}/permissions/${enc(request)}/reject`, body),
    },
    event: {
      /** Every event of the daemon, resuming after `since`. */
      subscribe: (since?: number, signal?: AbortSignal) => subscribe("/events", since, signal),
      session: (id: string, since?: number, signal?: AbortSignal) =>
        subscribe(`${s(id)}/events`, since, signal),
    },
    config: {
      get: () => get("/config"),
      set: (key: string, value: unknown) => call("PUT", `/config/${enc(key)}`, value),
      reset: (key: string) => call("DELETE", `/config/${enc(key)}`),
    },
    provider: { list: () => get("/provider"), account: () => get("/account") },
    model: { list: () => get<ModelEntry[]>("/model") },
    agent: { list: () => get("/agent") },
    command: { list: () => get("/command") },
    skill: { list: () => get("/skill") },
    mcp: {
      list: () => get("/mcp"),
      connect: (name: string) => post(`/mcp/${enc(name)}/connect`),
      disconnect: (name: string) => post(`/mcp/${enc(name)}/disconnect`),
    },
    find: {
      text: (pattern: string) => get(`/find${query({ pattern })}`),
      files: (query_: string) => get(`/find/file${query({ query: query_ })}`),
    },
    file: { read: (path: string) => get(`/file${query({ path })}`) },
    vcs: { status: () => get("/vcs"), diff: () => get("/vcs/diff") },
  }
}

export type TmrwClient = ReturnType<typeof createTmrwClient>
