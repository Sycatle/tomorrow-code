import { spawn, type ChildProcess } from "node:child_process"
import { createTmrwClient, type ClientOptions, type TmrwClient } from "./client"

export * from "./client"
export type { paths, components } from "./schema"

const DEFAULT_PORT = 7420

export interface Tmrw {
  client: TmrwClient
  url: string
  close(): void
}

/**
 * Starts the daemon (`tmrw daemon run`) unless one already answers on `port`, and returns a
 * client for it, as `createOpencode()` does for `opencode serve`.
 */
export async function createTmrw(
  options: { port?: number; token?: string; bin?: string } & Pick<ClientOptions, "fetch"> = {},
): Promise<Tmrw> {
  const url = `http://127.0.0.1:${options.port ?? DEFAULT_PORT}`
  const client = createTmrwClient({ baseUrl: url, token: options.token, fetch: options.fetch })
  const alive = () => client.health().then(() => true, () => false)
  let child: ChildProcess | undefined
  if (!(await alive())) {
    child = spawn(options.bin ?? "tmrw", ["daemon", "run"], { stdio: "ignore" })
    for (let i = 0; i < 100 && !(await alive()); i++) await new Promise((r) => setTimeout(r, 100))
    if (!(await alive())) {
      child.kill()
      throw new Error(`tmrw daemon did not answer on ${url}`)
    }
  }
  return { client, url, close: () => void child?.kill() }
}
