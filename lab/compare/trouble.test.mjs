import assert from 'node:assert/strict'
import { test } from 'node:test'
import { name, planRound, timeLeft, duration } from './plan.mjs'
import { CONDITIONS, Link, segment, weather } from './trouble.mjs'

const files = Array.from({ length: 20 }, (_, i) => `s_1_${String(i).padStart(3, '0')}.m4s`)

test('every player meets the same trouble in a round, and other rounds differ', () => {
  const all = (condition, seed, round) => {
    const { rate, meet } = weather(condition, seed, round)
    const luck = [1, 2, 3].flatMap(() => files.map((file) => meet(5, 'ok', file)?.status))
    return JSON.stringify([luck, Array.from({ length: 60 }, (_, time) => rate(time))])
  }
  for (const condition of ['errors', 'changing']) {
    assert.equal(all(condition, '1', 1), all(condition, '1', 1))
    assert.notEqual(all(condition, '1', 1), all(condition, '1', 2))
    assert.notEqual(all(condition, '1', 1), all(condition, '2', 1))
  }
})

test('the quality and the format that a player chose do not change its trouble', () => {
  const met = (names) => {
    const { meet } = weather('errors', '1', 1)
    return [1, 2].flatMap(() => names.map((file) => Boolean(meet(5, 'ok', file))))
  }
  const pictures = met(files)
  assert.ok(pictures.includes(true))
  assert.deepEqual(met(files.map((file) => file.replace('s_1', 's_0'))), pictures)
  // Another quality for every segment.
  assert.deepEqual(met(files.map((file, i) => file.replace('s_1', 's_' + (i % 3)))), pictures)
  const dash = (stream) =>
    files.map((_, i) => `chunk-stream${stream}-000${i < 9 ? 0 : ''}${i + 1}.m4s`)
  assert.deepEqual(met(dash(2)), pictures)
  // The sound has luck of its own.
  assert.notDeepEqual(met(dash(3)), pictures)
  assert.deepEqual(met(files.map((file) => file.replace('s_1', 's_3'))), met(dash(3)))
})

test('trouble comes as often as the method says', () => {
  const share = (condition) => {
    let count = 0
    for (let round = 0; round < 500; round++) {
      const { meet } = weather(condition, 'test', round)
      for (const file of files) if (meet(5, 'ok', file)) count++
    }
    return count / 500 / files.length
  }
  assert.ok(Math.abs(share('errors') - 0.1) < 0.01)
  assert.ok(Math.abs(share('cut') - 0.1) < 0.01)
  assert.ok(Math.abs(share('silent') - 0.05) < 0.01)
  assert.equal(share('steady'), 0)
  // One segment of twenty, and never one of the first or last two.
  for (const condition of ['missing', 'broken']) {
    assert.equal(share(condition), 0.05)
    for (let round = 0; round < 200; round++) {
      const { meet } = weather(condition, 'test', round)
      const hole = files.findIndex((file) => meet(5, 'ok', file))
      assert.ok(hole >= 2 && hole <= 17)
      const sound = `chunk-stream3-${String(hole + 1).padStart(5, '0')}.m4s`
      assert.deepEqual(
        [segment(sound), segment(files[hole])],
        [
          { number: hole, sound: true },
          { number: hole, sound: false },
        ],
      )
      // Every try and every quality.
      assert.ok(meet(50, 'ok', sound) && meet(60, 'ok', files[hole].replace('_1_', '_0_')))
    }
  }
})

test('trouble with a time begins and ends when the method says', () => {
  const outage = weather('outage', '1', 1)
  const status = (time) => outage.meet(time, 'ok', 'v_1.m3u8')?.status
  assert.deepEqual([9.9, 10.1, 17.9, 18.1].map(status), [undefined, 503, 503, undefined])
  const backup = weather('backup', '1', 1)
  assert.equal(backup.meet(9, 'a', files[0]), undefined)
  assert.equal(backup.meet(11, 'a', files[0]).status, 503)
  assert.equal(backup.meet(11, 'b', files[0]), undefined)
  const megabits = (time) => weather('collapse', '1', 1).rate(time) / 125_000
  assert.deepEqual([9, 11, 24, 26].map(megabits), [8, 0.3, 0.3, 8])
})

test('a changing link has as many slow stretches as fast ones, and nobody knows it before', () => {
  const rates = Array.from({ length: 300 }, (_, round) => weather('changing', 'x', round)).flatMap(
    ({ rate }) => [1, 10, 20, 30].map((time) => rate(time) / 125_000),
  )
  assert.ok(Math.min(...rates) >= 0.3 && Math.max(...rates) <= 8)
  const middle = weather('changing', 'x', 1).known / 125_000
  const slow = rates.filter((rate) => rate < middle).length / rates.length
  assert.ok(Math.abs(slow - 0.5) < 0.05, String(slow))
  assert.equal(weather('slow', 'x', 1).known, 150_000)
  assert.deepEqual(Object.keys(CONDITIONS).length, 11)
})

// What an answer of the server has to do here.
class Answer {
  destroyed = false
  written = 0
  write(part) {
    this.written += part.length
  }
  destroy() {
    this.destroyed = true
  }
  end() {
    this.ended = true
  }
}

test('all answers together get the rate of the link', async () => {
  // One megabyte a second, although every timer is late.
  const link = new Link({ rate: () => 1_000_000, delay: 0 })
  const answers = [new Answer(), new Answer(), new Answer()]
  const began = performance.now()
  await Promise.all(answers.map((answer) => link.send(answer, Buffer.alloc(200_000))))
  const seconds = (performance.now() - began) / 1000
  assert.ok(answers.every(({ written, ended }) => written === 200_000 && ended))
  assert.ok(seconds >= 0.59 && seconds < 1.2, String(seconds))
  // They shared it, so all three ended late.
  assert.ok(link.log.every(({ to }) => to > 0.5))
  // An idle link does not save up what it did not use.
  await new Promise((resolve) => setTimeout(resolve, 200))
  const again = performance.now()
  await link.send(new Answer(), Buffer.alloc(100_000))
  assert.ok(performance.now() - again >= 99)
})

test('a timer that is early does not make the link faster', async (t) => {
  const { setTimeout } = globalThis
  t.mock.method(globalThis, 'setTimeout', (done, wait) => setTimeout(done, wait / 2))
  const link = new Link({ rate: () => 1_000_000, delay: 0 })
  const began = performance.now()
  await link.send(new Answer(), Buffer.alloc(100_000))
  assert.ok(performance.now() - began >= 99)
})

test('an answer that breaks off or that nobody wants any more ends early', async () => {
  const link = new Link({ rate: () => 1_000_000, delay: 0 })
  const cut = new Answer()
  await link.send(cut, Buffer.alloc(50_000), 0.5)
  assert.deepEqual([cut.written, cut.destroyed, cut.ended], [25_000, true, undefined])
  const gone = new Answer()
  const sent = link.send(gone, Buffer.alloc(1_000_000))
  setTimeout(() => gone.destroy(), 50)
  await sent
  assert.ok(gone.written < 500_000)
})

test('the order of a round is mixed and follows from the seed', () => {
  const order = (round, seed) => planRound(round, { seed }).map(name)
  assert.equal(order(1, '1').length, 88)
  assert.equal(new Set(order(1, '1')).size, 88)
  assert.deepEqual(order(1, '1'), order(1, '1'))
  assert.notDeepEqual(order(1, '1').slice(0, 5), order(1, '2').slice(0, 5))
  const without = (list) => list.map((one) => one.replace(/,\d+,/, ',')).join()
  assert.notEqual(without(order(1, '1')), without(order(2, '1')))
  // No player has the better places.
  const places = Map.groupBy(
    Array.from({ length: 200 }, (_, round) => planRound(round, { seed: '1' })).flatMap((all) =>
      all.map(({ player }, place) => ({ player, place })),
    ),
    ({ player }) => player,
  )
  for (const [player, own] of places) {
    const mean = own.reduce((sum, { place }) => sum + place, 0) / own.length
    assert.ok(Math.abs(mean - 43.5) < 2, player)
  }
  assert.deepEqual(
    planRound(3, { seed: '1', formats: ['dash'], conditions: ['slow'], players: ['XVP'] }),
    [{ format: 'dash', condition: 'slow', round: 3, player: 'XVP' }],
  )
})

test('the time left follows from the sessions so far', () => {
  const one = { format: 'hls', condition: 'slow', player: 'XVP' }
  const other = { ...one, condition: 'steady' }
  const past = [
    { ...one, took: 100 },
    { ...one, took: 80 },
    { ...other, took: 30 },
  ]
  assert.equal(timeLeft([], [], 3), undefined)
  assert.equal(timeLeft([one, other, { ...one, player: 'hls.js' }], past, 2), (90 + 30 + 70) / 2)
  assert.deepEqual([59, 3600, 9000].map(duration), ['1 min', '1 h 0 min', '2 h 30 min'])
})
