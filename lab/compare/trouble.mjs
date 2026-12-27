// What goes wrong in each condition, and the link that everything of a session
// shares. What the conditions are for is in METHOD.md.
import { createHash } from 'node:crypto'
import { SECONDS, noise } from '../../packages/xvp-web/tests/fault-origin.mjs'

/** A number from 0 to 1 that follows from its arguments. */
export const chance = (...parts) =>
  createHash('sha256').update(parts.join('/')).digest().readUInt32BE() / 2 ** 32

const MEGABIT = 125_000

/** `rate` is in bytes a second at a time in seconds, and `trouble` says what is wrong
 * with one try of one media segment. `luck` gives a number from 0 to 1 for a name.
 * `known` is the rate that the browser learned before, if it is not the first one. */
export const CONDITIONS = {
  steady: {},
  slow: { rate: () => 1.2 * MEGABIT, delay: 100 },
  changing: {
    // The middle of all rates.
    known: MEGABIT * (0.3 * 8) ** 0.5,
    rate(time, luck) {
      let at = 0
      for (let step = 0; ; step++) {
        at += 2 + 3 * luck('length', step)
        // As many slow stretches as fast ones, on a scale of doublings.
        if (time < at) return 0.3 * MEGABIT * (8 / 0.3) ** luck('rate', step)
      }
    },
  },
  collapse: { rate: (time) => (time > 10 && time < 25 ? 0.3 : 8) * MEGABIT },
  errors: { trouble: (luck) => luck < 0.1 && { status: 503 } },
  cut: { trouble: (luck) => luck < 0.1 && { cut: 0.5 } },
  silent: { trouble: (luck) => luck < 0.05 && { silent: true } },
  outage: { every: (time) => time > 10 && time < 18 && { status: 503 } },
  missing: { lost: { status: 404 } },
  broken: { lost: { damage: noise } },
  backup: { every: (time, server) => time > 10 && server === 'a' && { status: 503 } },
}

// The stream after the three qualities.
const SOUND = '3'

/** The place of a media segment in the film, from 0, and whether it is sound. */
export function segment(file) {
  const [, stream, number] = /^s_(\d)_(\d+)\.m4s$/.exec(file) ?? []
  if (stream) return { number: Number(number), sound: stream === SOUND }
  const [, channel, count] = /^chunk-stream(\d)-(\d+)\.m4s$/.exec(file) ?? []
  if (channel) return { number: Number(count) - 1, sound: channel === SOUND }
}

/** The trouble of one session. It follows from the seed and the round alone, so every
 * player meets the same. */
export function weather(condition, seed, round) {
  const {
    rate = () => 8 * MEGABIT,
    delay = 40,
    trouble,
    every,
    lost,
    known,
  } = CONDITIONS[condition]
  const luck = (...parts) => chance(seed, condition, round, ...parts)
  // Not the first two segments and not the last two.
  const hole = 2 + Math.floor(luck('hole') * (SECONDS / 2 - 4))
  const tries = new Map()
  return {
    delay,
    known: known ?? rate(0, luck),
    rate: (time) => rate(time, luck),
    /** What is wrong with this request, if anything is. */
    meet(time, server, file) {
      const general = every?.(time, server)
      if (general) return general
      const { number, sound } = segment(file) ?? {}
      if (number === undefined) return
      if (lost && number === hole) return lost
      // The same in every quality. Players choose different ones and still meet the
      // same trouble at the same place.
      const place = `${sound ? 'sound' : 'picture'} ${number}`
      const count = (tries.get(place) ?? 0) + 1
      tries.set(place, count)
      return trouble?.(luck(place, count)) || undefined
    },
  }
}

/** Everything that a session loads shares this link. */
export class Link {
  // Until when the link is busy with what it was given.
  #free = 0
  #sending = 0
  #began = performance.now()
  /** One entry for each answer: path, start and end in seconds, and bytes. */
  log = []

  constructor({ rate, delay }) {
    this.rate = rate
    this.wait = delay
  }

  /** Set the clock of the trouble to zero. */
  restart() {
    this.#began = performance.now()
  }

  get time() {
    return (performance.now() - this.#began) / 1000
  }

  delay() {
    return new Promise((resolve) => setTimeout(resolve, this.wait))
  }

  async send(res, body, cut = 1) {
    const end = Math.floor(body.length * cut)
    const entry = { path: res.req?.url, from: this.time, to: undefined, bytes: 0 }
    this.log.push(entry)
    // A timer is mostly a little late. While the link is in use, the next part begins
    // when the last one should have ended, so that the rate is the promised one.
    if (!this.#sending++) this.#free = Math.max(this.#free, performance.now())
    try {
      while (entry.bytes < end && !res.destroyed) {
        // A fiftieth of a second at a time, so that answers share the link evenly.
        const rate = this.rate(this.time)
        const part = body.subarray(entry.bytes, Math.min(end, entry.bytes + Math.ceil(rate / 50)))
        const ready = (this.#free += (part.length / rate) * 1000)
        // Now and then a timer is early, and the link must not get faster by that.
        let early
        while ((early = ready - performance.now()) > 0)
          await new Promise((resolve) => setTimeout(resolve, early))
        if (res.destroyed) break
        res.write(part)
        entry.bytes += part.length
      }
    } finally {
      this.#sending--
      entry.to = this.time
    }
    if (cut < 1) res.destroy()
    else res.end()
  }
}
