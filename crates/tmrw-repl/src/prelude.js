// The REPL's own globals, set up once per context. `host` is the Rust side:
// log(level, text) and queue(id, name, inputJson). The engine's own handle
// stays under `__repl`, out of the script's way.
(host) => {
  'use strict'
  const pending = new Map()
  let nextId = 0
  const show = (value) => {
    if (typeof value === 'string') return value
    if (value === undefined) return undefined
    if (typeof value === 'function' || typeof value === 'symbol') return String(value)
    try {
      const text = JSON.stringify(value, (_, v) => (typeof v === 'bigint' ? v.toString() : v), 2)
      return text === undefined ? String(value) : text
    } catch {
      return String(value)
    }
  }
  const format = (args) => {
    let parts = [...args]
    if (typeof parts[0] === 'string' && parts.length > 1) {
      const rest = parts.slice(1)
      const head = parts[0].replace(/%[sdifjoO%]/g, (mark) => {
        if (mark === '%%') return '%'
        if (rest.length === 0) return mark
        const arg = rest.shift()
        switch (mark) {
          case '%d':
          case '%i':
            return String(parseInt(arg, 10))
          case '%f':
            return String(Number(arg))
          default:
            return String(show(arg))
        }
      })
      parts = [head, ...rest]
    }
    return parts.map((part) => String(show(part))).join(' ')
  }
  const out = (...args) => host.log(0, format(args))
  const err = (...args) => host.log(1, format(args))
  globalThis.self = { log: out }
  globalThis.console = { log: out, info: out, debug: out, warn: err, error: err }
  const call = (name, input) =>
    new Promise((resolve, reject) => {
      const text = JSON.stringify(input === undefined ? {} : input)
      if (text === undefined) throw new TypeError(`${name}: its input can't be written as JSON`)
      const id = ++nextId
      pending.set(id, { resolve, reject })
      host.queue(id, name, text)
    })
  const api = {
    main: undefined,
    install(names) {
      for (const name of names) {
        Object.defineProperty(globalThis, name, {
          value: (input) => call(name, input),
          writable: true,
          configurable: true,
        })
      }
    },
    settle(id, ok, text) {
      const waiter = pending.get(id)
      if (waiter === undefined) return
      pending.delete(id)
      if (ok) {
        let value
        try {
          value = JSON.parse(text)
        } catch {
          value = text
        }
        waiter.resolve(value)
      } else {
        waiter.reject(new Error(text))
      }
    },
    forget() {
      pending.clear()
    },
    show(completion) {
      return show(completion === undefined || completion === null ? undefined : completion.value)
    },
    describe(error) {
      if (error instanceof Error) {
        return [`${error.name}: ${error.message}`, typeof error.stack === 'string' ? error.stack : '']
      }
      return [`Uncaught ${String(show(error))}`, '']
    },
  }
  Object.defineProperty(globalThis, '__repl', { value: api })
}
