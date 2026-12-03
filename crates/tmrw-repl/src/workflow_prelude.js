// Globals of a workflow script, run once in its own context before the script.
// The guards keep a script replayable: no clock, no randomness.
(() => {
  'use strict'
  const refuse = (what) => () => {
    throw new Error(`${what} is not available in workflow scripts: they must be deterministic so a run can resume. Pass the value in through args, or ask an agent() for it.`)
  }
  const Dated = function Date() {
    refuse('new Date()')()
  }
  Dated.now = refuse('Date.now()')
  Object.defineProperty(globalThis, 'Date', { value: Dated, writable: true, configurable: true })
  Math.random = refuse('Math.random()')
  const run = (task) => (typeof task === 'function' ? task() : task)
  Object.defineProperty(globalThis, 'parallel', {
    value: (tasks) => Promise.all([...tasks].map(run)),
    writable: true,
    configurable: true,
  })
  Object.defineProperty(globalThis, 'pipeline', {
    value: async (initial, ...steps) => {
      let value = initial
      for (const step of steps) value = await step(value)
      return value
    },
    writable: true,
    configurable: true,
  })
  Object.defineProperty(globalThis, 'phase', {
    value: async (title, body) => {
      await globalThis.__phase({ title })
      return typeof body === 'function' ? body() : undefined
    },
    writable: true,
    configurable: true,
  })
})()
