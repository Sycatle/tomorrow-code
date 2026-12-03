// What the REPL tool adds to the engine's globals: `$` over the Bash tool, as Bun.$ reads,
// `tools.Name` for every tool, and `preview`.
;(() => {
  'use strict'
  const quote = (value) => {
    const text = String(value)
    return /^[A-Za-z0-9_@%+=,./:-]+$/.test(text) ? text : `'${text.replaceAll("'", "'\\''")}'`
  }
  const run = async (command, nothrow, timeout) => {
    try {
      const out = await Bash(timeout === undefined ? { command } : { command, timeout })
      return typeof out === 'string' ? { stdout: out, stderr: '', exitCode: 0 } : out
    } catch (error) {
      const exit = /^Exit code (\d+)\n?/.exec(error.message)
      if (exit === null) throw error
      const result = { stdout: error.message.slice(exit[0].length), stderr: '', exitCode: Number(exit[1]) }
      if (nothrow) return result
      throw new Error(
        `Command failed with exit code ${exit[1]}: ${command}\n${result.stdout}\n` +
          '($ throws on a non-zero exit, as Bun.$ does; use (await $`cmd`.nothrow()).exitCode to inspect it instead)',
      )
    }
  }
  globalThis.$ = (strings, ...values) => {
    const command =
      typeof strings === 'string'
        ? strings
        : strings.reduce((line, part, i) => line + part + (i < values.length ? quote(values[i]) : ''), '')
    let nothrow = false
    let timeout
    let started
    const start = () => (started ??= run(command, nothrow, timeout))
    const shell = {
      nothrow() {
        nothrow = true
        return shell
      },
      timeout(ms) {
        timeout = ms
        return shell
      },
      then: (ok, ko) => start().then(ok, ko),
      catch: (ko) => start().catch(ko),
      finally: (f) => start().finally(f),
      text: async () => (await start()).stdout,
      json: async () => JSON.parse((await start()).stdout),
      lines: async () => (await start()).stdout.split('\n').filter((line) => line !== ''),
    }
    return shell
  }
  globalThis.tools = new Proxy({}, { get: (_, name) => globalThis[name] })
  globalThis.preview = (out, chars = 1000) => {
    const text =
      typeof out === 'string' ? out : out !== null && typeof out?.stdout === 'string' ? out.stdout : JSON.stringify(out)
    return text.length <= chars ? text : `${text.slice(0, chars)}… [${text.length - chars} more characters]`
  }
})()
