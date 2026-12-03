// Full cycle of the fork's scripts on tmrw: create, prompt, events, permission, abort, fork.
import { createTmrw } from "../src/index"

const tmrw = await createTmrw()
const { client } = tmrw
const stop = new AbortController()
try {
  const created = (await client.session.create({
    text: "Create a file hello.txt containing hi, then say done.",
    cwd: process.cwd(),
    permission: "default",
  })) as { id: string }
  const id = created.id

  const events = (async () => {
    for await (const event of client.event.session(id, undefined, stop.signal)) {
      console.log("event", event.id, JSON.stringify(event.data).slice(0, 120))
    }
  })().catch(() => {})

  await client.session.promptAsync(id, "Count slowly to one hundred.")
  for (let i = 0; i < 10; i++) {
    for (const waiting of (await client.session.permissions(id)) as { id: string }[]) {
      await client.session.reply(id, waiting.id, { type: "allow" })
    }
    await new Promise((r) => setTimeout(r, 500))
  }

  await client.session.abort(id)
  await client.session.fork(id, "Summarize what this session did.")
  console.log(JSON.stringify(await client.session.children(id)))
  await client.session.delete(id)
  stop.abort()
  await events
} finally {
  tmrw.close()
}
