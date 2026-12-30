import { createCanvas, loadImage } from '@napi-rs/canvas'
import { readdirSync, readFileSync } from 'node:fs'
import { streamRoutes } from '../../../lab/shared/streams.mjs'
import { ask, expect, prepare, test, toggle } from './browser.mjs'
import { origin } from './origin.mjs'

// What `<xvp-player>` offers to a page: its attributes, children, slots, methods and events. How
// its controls behave is in controls.spec.mjs. Every path of the host is a film of a minute,
// except those below.
const svg = (width, content = '') =>
  'data:image/svg+xml,' +
  encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="90">${content}</svg>`,
  )
const picture = svg(160)
/** Two pictures of the timeline on one sheet, a red one and a blue one. */
const board = svg(
  320,
  '<rect width="160" height="90" fill="red"/><rect x="160" width="160" height="90" fill="blue"/>',
)

const documents = {
  '/en.vtt': 'WEBVTT\n\n00:00.000 --> 00:50.000\nHello\n',
  '/fr.vtt': 'WEBVTT\n\n00:00.000 --> 00:50.000\nBonjour\n',
  '/chapters.vtt': 'WEBVTT\n\n00:00.000 --> 00:30.000\nDawn\n\n00:30.000 --> 01:00.000\nDusk\n',
  '/pictures.vtt':
    `WEBVTT\n\n00:00.000 --> 00:30.000\n${board}#xywh=0,0,160,90\n\n` +
    `00:30.000 --> 01:00.000\n${board}#xywh=160,0,160,90\n`,
}

let host
test.beforeEach(async () => {
  host = await origin()
  for (const [path, text] of Object.entries(documents))
    host.routes.set(path, (_, res) => res.writeHead(200, { 'Content-Type': 'text/vtt' }).end(text))
  // A clip of four seconds.
  const clip = readFileSync('testdata/Clip.mp4')
  host.routes.set('/clip.mp4', (req, res) => {
    const [, from, to] = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range) ?? []
    const part = clip.subarray(+from, to ? +to + 1 : clip.length)
    const range = `bytes ${from}-${+from + part.length - 1}/${clip.length}`
    res.setHeader('Access-Control-Expose-Headers', 'Content-Range')
    res.writeHead(206, { 'Content-Type': 'video/mp4', 'Content-Range': range }).end(part)
  })
})
test.afterEach(() => host?.close())

/** Which films were asked for. */
const films = () => [
  ...new Set(host.requests.map(({ path }) => path).filter((path) => path.endsWith('.mp4'))),
]
const state = (page) => ask(page, (player) => player.state)
const heard = (page, type) =>
  page.evaluate((name) => window.heard.filter((event) => event.type === name), type)
const PLAYLIST = 'application/vnd.apple.mpegurl'
/** The stream of the test clips, next to the masters that a test makes of its own. */
function serveStream() {
  for (const name of readdirSync('testdata/stream')) {
    const bytes = readFileSync('testdata/stream/' + name)
    if (name.endsWith('.mp4'))
      host.routes.set('/' + name, (req, res) => {
        const [, from, to] = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range ?? 'bytes=0-')
        const part = bytes.subarray(+from, to ? +to + 1 : bytes.length)
        const range = `bytes ${from}-${+from + part.length - 1}/${bytes.length}`
        res.setHeader('Access-Control-Expose-Headers', 'Content-Range')
        res.writeHead(206, { 'Content-Type': 'video/mp4', 'Content-Range': range }).end(part)
      })
    else host.routes.set('/' + name, (_, res) => res.setHeader('Content-Type', PLAYLIST).end(bytes))
  }
}
/** Open the settings at one of their pages. */
async function settings(page, ...names) {
  await page.locator('#stage').hover({ position: { x: 40, y: 90 } })
  await page.locator('#settings').click()
  for (const name of names) await page.locator('#menu').getByRole('menuitem', { name }).click()
}

/** A page with nothing but this markup. `setup` runs before it. The page builds itself, because a
 * question from outside counts as a press. */
async function place(page, html, setup = () => {}) {
  await page.addInitScript(`window.setup = ${setup}`)
  await page.addInitScript(
    ([markup, url]) => {
      window.heard = []
      const build = () => {
        for (const sheet of document.querySelectorAll('link[rel=stylesheet], style')) sheet.remove()
        for (const type of ['titlechange', 'statechange', 'error', 'retry', 'ended'])
          document.addEventListener(
            type,
            ({ target, detail }) => {
              if (target.localName !== 'xvp-player') return
              const { index, count, title, code, status, state: now } = detail ?? {}
              window.heard.push({ type, index, count, title, code, status, state: now })
            },
            true,
          )
        document.body.className = ''
        document.body.innerHTML = `<style>
          body { margin: 0; font: 16px sans-serif }
          xvp-player { display: block; width: 640px; aspect-ratio: 16 / 9 }
        </style><main></main>`
        window.setup(url)
        document.querySelector('main').innerHTML = markup
      }
      // The script of the build has defined the element by then.
      addEventListener('DOMContentLoaded', build)
    },
    [html, host.url],
  )
  await page.goto('/')
}

test('behind a poster nothing loads until someone reaches for it', async ({ page }) => {
  await place(page, `<xvp-player src="${host.url}/a.mp4" poster="${picture}"></xvp-player>`)
  const start = page.getByRole('button', { name: 'Play video' })
  await expect(start).toBeVisible()
  await expect(page.locator('#poster')).toBeVisible()
  await page.waitForTimeout(400)
  expect(await ask(page, (player) => [player.state, Boolean(player.player)])).toEqual([
    'idle',
    false,
  ])
  // The engine comes with the pointer, and the video with the press.
  await page.locator('#stage').hover()
  await expect.poll(() => ask(page, (player) => Boolean(player.player))).toBe(true)
  expect(films()).toEqual([])
  await start.click()
  await expect.poll(() => state(page)).toBe('playing')
  await expect(page.locator('#poster')).toBeHidden()
  expect(films()).toEqual(['/a.mp4'])
  // One request brings the start of the film. A second one would only make people wait.
  const starts = host.requests.filter(({ range }) => /^bytes=\d{1,6}-/.test(range))
  expect(starts.map(({ range }) => range)).toEqual(['bytes=0-8388607'])
})

test('attributes choose the title, where it starts and when it loads', async ({ page }) => {
  await place(
    page,
    `<xvp-player src="${host.url}/a.mp4" preload="none" start="30" muted
      heading="A film"><a href="a.mp4">Download</a></xvp-player>`,
  )
  await page.waitForTimeout(300)
  expect(films()).toEqual([])
  await ask(page, (player) => player.setAttribute('preload', 'auto'))
  await expect.poll(() => state(page)).toBe('paused')
  expect(await ask(page, (player) => [player.currentTime, player.muted, player.paused])).toEqual([
    30,
    true,
    true,
  ])
  await expect(page.locator('#heading')).toHaveText('A film')
  // Other content inside is for browsers without the player.
  await expect(page.getByRole('link', { name: 'Download' })).toBeHidden()
  // Another address is another title. Another name is not.
  await ask(page, (player) => player.setAttribute('heading', 'The film'))
  await expect(page.locator('#heading')).toHaveText('The film')
  expect(films()).toEqual(['/a.mp4'])
  await ask(page, (player, src) => player.setAttribute('src', src), host.url + '/b.mp4')
  await expect.poll(films).toEqual(['/a.mp4', '/b.mp4'])
  await expect.poll(() => ask(page, (player) => player.currentTime)).toBe(30)
})

test('attributes are properties for a framework, which takes them back with null', async ({
  page,
}) => {
  // Frameworks also make elements before the script of the player has run.
  await page.addInitScript((url) => {
    window.early = document.createElement('xvp-player')
    Object.assign(window.early, { src: url + '/a.mp4', heading: 'A film', preload: 'auto' })
    Object.assign(window.early, { start: 30, loop: true, volume: 0.4 })
  }, host.url)
  await place(page, '')
  await page.evaluate(() => document.querySelector('main').append(window.early))
  await expect.poll(() => state(page)).toBe('paused')
  const read = () =>
    ask(page, ({ src, protocol, start, heading, poster, loop, autoplay, preload, volume }) => {
      return { src, protocol, start, heading, poster, loop, autoplay, preload, volume }
    })
  expect(await read()).toEqual({
    src: host.url + '/a.mp4',
    protocol: '',
    start: 30,
    heading: 'A film',
    poster: '',
    loop: true,
    autoplay: false,
    preload: 'auto',
    volume: 0.4,
  })
  expect(await ask(page, (player) => player.currentTime)).toBe(30)

  // Several at once open one title, and an address reads as a whole one.
  const base = new URL(page.url()).origin
  await page.route(base + '/b.mp4', (route) => route.fulfill({ status: 404 }))
  const opened = await ask(page, async (player) => {
    const states = []
    player.addEventListener('statechange', ({ detail }) => states.push(detail.state))
    Object.assign(player, { src: '/b.mp4', start: null, heading: undefined, loop: false })
    Object.assign(player, { labels: null })
    await new Promise((done) => player.addEventListener('error', done, { once: true }))
    return states.filter((name) => name === 'loading').length
  })
  expect(opened).toBe(1)
  expect(await read()).toMatchObject({ src: base + '/b.mp4', start: 0, heading: '', loop: false })
  expect(await ask(page, (player) => player.getAttributeNames().sort())).toEqual(['preload', 'src'])
  await ask(page, (player) => (player.src = null))
  await expect.poll(() => state(page)).toBe('idle')
  expect(await ask(page, (player) => [player.src, player.hasAttribute('src')])).toEqual(['', false])
})

test('the manifest and the engine load beside each other, each of them once', async ({ page }) => {
  streamRoutes(host.routes)
  // The engine is late. The manifest is on the site of the page, which has a cookie.
  let loaded = false
  const engines = []
  await page.route(/xvp_bg.*wasm$/, async (route) => {
    engines.push(route.request().url())
    await new Promise((done) => setTimeout(done, 500))
    loaded = true
    await route.continue()
  })
  const manifests = []
  await page.route(/film\.m3u8/, async (route) => {
    const { cookie } = await route.request().allHeaders()
    manifests.push({ loaded, cookie })
    const answer = await route.fetch({ url: host.url + '/vod.m3u8' })
    const body = (await answer.text()).replaceAll(/^vod/gm, host.url + '/vod')
    await route.fulfill({ body, contentType: 'application/vnd.apple.mpegurl' })
  })
  await place(page, '<xvp-player src="/film.m3u8"></xvp-player>', () => {
    document.cookie = 'visitor=one'
  })
  await expect.poll(() => state(page)).toBe('paused')
  expect(manifests).toEqual([{ loaded: false, cookie: undefined }])
  expect(engines).toHaveLength(1)

  // The request for analytics carries what only the engine knows.
  const addresses = []
  page.on('request', (request) => addresses.push(request.url()))
  await ask(page, (player) =>
    player.open('/film.m3u8?again', {
      adaptive: { analytics: { contentId: 'film', sessionId: 'one' } },
    }),
  )
  await expect.poll(() => state(page)).toBe('paused')
  const again = addresses.filter((address) => address.includes('film.m3u8'))
  expect(again).toEqual([expect.stringContaining('CMCD=')])
})

test('what only files need loads with the first file, and never for a stream', async ({ page }) => {
  streamRoutes(host.routes)
  const modules = []
  page.on('request', (request) => {
    if (/files_bg.*wasm$/.test(request.url())) modules.push(request.url())
  })
  await place(page, `<xvp-player src="${host.url}/vod.m3u8"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('paused')
  expect(modules).toEqual([])
  for (const _ of [1, 2]) {
    await ask(page, (player, address) => player.open(address), host.url + '/a.mp4')
    await expect.poll(() => state(page)).toBe('paused')
  }
  expect(modules).toHaveLength(1)
})

test('the player picks a size that fits, and viewers can pick another', async ({ page }) => {
  host.routes.set('/720.mp4', (_, res) => res.writeHead(404).end())
  await place(
    page,
    `<xvp-player>${[1080, 360, 720]
      .map((height) => `<source src="${host.url}/${height}.mp4" height="${height}" />`)
      .join('')}</xvp-player>`,
  )
  await expect.poll(() => state(page)).toBe('paused')
  expect(films()).toEqual(['/360.mp4'])
  await ask(page, (player) => (player.currentTime = 20))
  await settings(page)
  const menu = page.locator('#menu')
  await expect(menu.getByRole('menuitem', { name: 'Quality' })).toContainText('Auto · 360p')
  await menu.getByRole('menuitem', { name: 'Quality' }).click()
  await expect(menu.getByRole('menuitemradio')).toHaveText(['Auto', '1080p', '720p', '360p'])
  await menu.getByRole('menuitemradio', { name: '1080p' }).click()
  await expect.poll(films).toEqual(['/360.mp4', '/1080.mp4'])
  await expect.poll(() => state(page)).toBe('paused')
  expect(await ask(page, (player) => player.currentTime)).toBeCloseTo(20, 1)

  // A size that does not play gives way to the one before.
  await settings(page, 'Quality')
  await menu.getByRole('menuitemradio', { name: '720p' }).click()
  await expect(page.locator('#bump')).toHaveText('Can’t play 720p')
  await expect.poll(() => state(page)).toBe('paused')
  expect(await ask(page, (player) => player.currentTime)).toBeCloseTo(20, 1)
  expect(await heard(page, 'error')).toEqual([])
})

test('the next source plays when one does not', async ({ page }) => {
  await place(
    page,
    `<xvp-player><source src="${host.url}/missing" /><source src="${host.url}/b.mp4" /></xvp-player>`,
  )
  await page.locator('#start').click()
  await expect.poll(() => state(page)).toBe('playing')
  expect(films()).toEqual(['/b.mp4'])
  expect(await heard(page, 'error')).toEqual([])
  await expect(page.locator('#retry')).toBeHidden()
})

test('a title that plays from nowhere says so once, and the page decides about a retry', async ({
  page,
}) => {
  await place(page, `<xvp-player src="${host.url}/missing" heading="A film"></xvp-player>`)
  const retry = page.getByRole('button', { name: 'Try again' })
  await expect(retry).toBeVisible()
  await expect(page.locator('#status')).toHaveText('The server did not deliver this video.')
  const failure = { type: 'error', code: 'http', status: 404 }
  expect(await heard(page, 'error')).toEqual([failure])
  const count = () => host.requests.length
  const before = count()
  await page.evaluate(() =>
    document
      .querySelector('xvp-player')
      .addEventListener('retry', (event) => event.preventDefault(), { once: true }),
  )
  await retry.click()
  await page.waitForTimeout(300)
  expect(count()).toBe(before)
  await expect(retry).toBeVisible()
  await retry.click()
  await expect.poll(count).toBeGreaterThan(before)
  await expect.poll(() => heard(page, 'error')).toEqual([failure, failure])
})

test('tracks bring subtitles, chapters and pictures, also later', async ({ page }) => {
  const track = (file, rest) => `<track src="${host.url}/${file}.vtt" ${rest} />`
  await place(
    page,
    `<xvp-player src="${host.url}/a.mp4">
      ${track('en', 'kind="subtitles" srclang="en" label="English" default')}
      ${track('chapters', 'kind="chapters"')}
      ${track('pictures', 'kind="metadata" label="thumbnails"')}
    </xvp-player>`,
  )
  const cue = page.locator('[data-xvp-captions]')
  await expect(cue).toHaveText('Hello')
  const { x, y, width } = await page.locator('#timeline').boundingBox()
  const blue = () =>
    page
      .locator('#peek canvas')
      .evaluate((canvas) => [...canvas.getContext('2d').getImageData(9, 9, 1, 1).data])
  await page.mouse.move(x + width * 0.25, y + 8)
  await expect(page.locator('#peek')).toContainText('Dawn')
  await expect.poll(blue).toEqual([255, 0, 0, 255])
  await page.mouse.move(x + width * 0.75, y + 8)
  await expect(page.locator('#peek')).toContainText('Dusk')
  await expect.poll(blue).toEqual([0, 0, 255, 255])

  // A script adds another language to the title that is open.
  const before = films().length
  await ask(
    page,
    (player, src) =>
      player.append(
        Object.assign(document.createElement('track'), {
          kind: 'subtitles',
          srclang: 'fr',
          label: 'Français',
          src,
        }),
      ),
    host.url + '/fr.vtt',
  )
  await settings(page, /^Subtitles/)
  await page.getByRole('menuitemradio', { name: 'Français' }).click()
  await expect(cue).toHaveText('Bonjour')
  expect(films().length).toBe(before)
  expect(await state(page)).toBe('paused')
})

for (const [lang, subtitles, action] of [
  ['en', 'Subtitles', 'Show the time left'],
  ['ar', 'الترجمة', 'عرض الوقت المتبقي'],
]) {
  test('the names of captions and time explain the buttons in ' + lang, async ({ page }) => {
    await place(
      page,
      '<xvp-player lang="' +
        lang +
        '" src="' +
        host.url +
        '/clip.mp4" preload="auto">' +
        '<track kind="subtitles" srclang="en" label="English" src="' +
        host.url +
        '/en.vtt"/>' +
        '</xvp-player>',
    )
    await expect.poll(() => state(page)).toBe('paused')
    const cc = page.locator('#cc')
    await expect(cc).toHaveAccessibleName(subtitles)
    await expect(cc).not.toHaveAttribute('aria-haspopup')
    await cc.click()
    await expect(cc).toHaveAccessibleName(subtitles)
    await expect(cc).toHaveAttribute('aria-pressed', 'true')
    await expect(page.locator('#time')).toHaveAccessibleName(new RegExp('0:00.*0:04.*' + action))
  })
}

test('remember keeps a language and off, independent of track order', async ({ page }) => {
  await place(
    page,
    '<xvp-player remember src="' +
      host.url +
      '/clip.mp4" preload="auto">' +
      '<track kind="subtitles" srclang="en" label="English" default src="' +
      host.url +
      '/en.vtt"/>' +
      '<track kind="subtitles" srclang="fr" label="Français" src="' +
      host.url +
      '/fr.vtt"/>' +
      '</xvp-player>',
  )
  const cue = page.locator('[data-xvp-captions]')
  const cc = page.locator('#cc')
  await expect(cue).toHaveText('Hello')
  await cc.click()
  await page.getByRole('menuitemradio', { name: 'Français' }).click()
  await expect(cue).toHaveText('Bonjour')
  await page.reload()
  await expect(cue).toHaveText('Bonjour')
  await expect(cc).toHaveAttribute('aria-haspopup', 'menu')
  await ask(page, (player) => player.querySelector('[srclang=fr]').remove())
  await expect(cue).toHaveText('Hello')
  await cc.press('c')
  await expect(cue).toBeEmpty()
  await page.reload()
  await expect.poll(() => state(page)).toBe('paused')
  await expect(cue).toBeEmpty()
  await expect(cc).toHaveAttribute('aria-pressed', 'false')
})

test('a list moves on by itself and leaves out what does not play', async ({ page }) => {
  await place(page, '<xvp-player></xvp-player>')
  await expect(page.locator('#play')).toBeHidden()
  await ask(
    page,
    (player, url) => {
      player.open([
        { source: url + '/clip.mp4', title: 'One' },
        { source: url + '/missing', title: 'Two' },
        { source: url + '/a.mp4', title: 'Three' },
      ])
      player.muted = true
      player.play()
    },
    host.url,
  )
  await expect(page.locator('#heading')).toHaveText('One')
  await expect.poll(() => state(page)).toBe('playing')
  await expect(page.locator('#heading')).toHaveText('Three', { timeout: 15000 })
  await expect(page.locator('#bump')).toContainText('Two')
  await expect.poll(() => state(page)).toBe('playing')
  const titles = (await heard(page, 'titlechange')).map(({ index, count, title }) => [
    index,
    count,
    title,
  ])
  expect(titles).toEqual([
    [0, 3, 'One'],
    [1, 3, 'Two'],
    [2, 3, 'Three'],
  ])
  expect(await heard(page, 'error')).toHaveLength(1)

  await page.locator('#stage').hover({ position: { x: 60, y: 90 } })
  await expect(page.locator('#next')).toBeDisabled()
  await settings(page, 'Playlist')
  const rows = page.getByRole('menuitemradio')
  await expect(rows).toHaveText(['One', 'Two', 'Three'])
  await expect(rows.nth(2)).toBeChecked()
  await rows.first().click()
  await expect(page.locator('#heading')).toHaveText('One')
  await expect.poll(() => state(page)).toBe('playing')
  // The way back leaves the broken one out, too.
  await page.keyboard.press('Shift+N')
  await expect(page.locator('#heading')).toHaveText('Three')
  await page.keyboard.press('Shift+P')
  await expect(page.locator('#heading')).toHaveText('One')
})

test('adding the same subtitle file twice keeps one choice', async ({ page }) => {
  await place(page, `<xvp-player src="${host.url}/a.mp4"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('paused')
  await ask(page, (player) => {
    for (let i = 0; i < 2; i++) {
      const source = new File(['WEBVTT\n\n00:00.000 --> 01:00.000\nMine'], 'mine.vtt', {
        lastModified: 1,
      })
      player.addSubtitles({ source, label: source.name })
    }
  })
  await settings(page, /^Subtitles/)
  await expect(page.getByRole('menuitemradio', { name: 'mine.vtt' })).toHaveCount(1)
})

test('a subtitle file above the size limit is rejected before reading', async ({ page }) => {
  await place(page, `<xvp-player src="${host.url}/a.mp4"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('paused')
  await ask(page, (player) => {
    const source = new File([], 'large.sup')
    Object.defineProperty(source, 'size', { value: 32 * 1024 * 1024 + 1 })
    source.arrayBuffer = () => {
      window.readLargeFile = true
      return Promise.reject(new Error('Too large'))
    }
    player.addSubtitles({ source })
  })
  await expect(page.getByText('These subtitles can’t be read.').first()).toBeVisible()
  expect(await page.evaluate(() => window.readLargeFile)).toBeFalsy()
})

test('a page can open titles itself and return to that of its markup', async ({ page }) => {
  await place(page, `<xvp-player src="${host.url}/a.mp4" heading="A film"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('paused')
  const now = await ask(
    page,
    (player, url) => {
      player.open({ source: url + '/b.mp4', title: 'Another', options: { startTime: 12 } })
      player.play()
      return [player.state, player.paused, player.currentTime]
    },
    host.url,
  )
  // It is on its way at once.
  expect(now).toEqual(['loading', false, 12])
  await expect.poll(() => state(page)).toBe('playing')
  expect(await ask(page, (player) => player.currentTime)).toBeGreaterThanOrEqual(12)
  await expect(page.locator('#heading')).toHaveText('Another')
  await ask(page, (player) => {
    player.addSubtitles({ source: new Blob(['WEBVTT\n\n00:00.000 --> 01:00.000\nMine']) })
    player.showMessage('Welcome back')
  })
  await expect(page.locator('[data-xvp-captions]')).toHaveText('Mine')
  await expect(page.locator('#bump')).toHaveText('Welcome back')
  await ask(page, (player) => player.load())
  await expect(page.locator('#heading')).toHaveText('A film')
  await expect.poll(() => state(page)).toBe('paused')
  await expect(page.locator('[data-xvp-captions]')).toBeEmpty()
})

test('a page can prepare a source, and change the menu and the words', async ({ page }) => {
  await place(
    page,
    `<xvp-player lang="ar" src="${host.url}/a.mp4" preload="none"></xvp-player>`,
    (url) => {
      new MutationObserver(() => {
        const player = document.querySelector('xvp-player')
        if (!player || player.prepare) return
        player.prepare = async (choice) => ({ ...choice, source: url + '/signed.mp4' })
        player.settings = (items) => [
          ...items.filter(({ id }) => id !== 'speed'),
          { label: 'Report', run: () => (window.reported = true) },
        ]
        player.labels = { settings: 'Options', play: 'Go' }
        try {
          player.labels = { nothing: 'x' }
        } catch (error) {
          window.refused = error.name
          player.labels = { settings: 'Options', play: 'Go' }
        }
      }).observe(document.querySelector('main'), { childList: true })
    },
  )
  expect(await page.evaluate(() => window.refused)).toBe('TypeError')
  await page.getByRole('button', { name: 'تشغيل الفيديو' }).click()
  await expect.poll(() => state(page)).toBe('playing')
  expect(films()).toEqual(['/signed.mp4'])
  await toggle(page)
  await expect(page.getByRole('button', { name: 'Go', exact: true })).toBeVisible()
  await page.getByRole('button', { name: 'Options' }).click()
  const menu = page.locator('#menu')
  await expect(menu.getByRole('menuitem', { name: 'سرعة التشغيل' })).toHaveCount(0)
  await menu.getByRole('menuitem', { name: 'Report' }).click()
  await expect(menu).toBeHidden()
  expect(await page.evaluate(() => window.reported)).toBe(true)
})

test('slots, parts and variables make it look like the page', async ({ page }) => {
  await place(
    page,
    `<style>
      xvp-player { --xvp-accent: rgb(1, 2, 3); --xvp-radius: 9px }
      xvp-player::part(play) { color: rgb(4, 5, 6) }
      xvp-player::part(mute) { display: none }
    </style>
    <xvp-player src="${host.url}/a.mp4">
      <button slot="controls" onclick="window.shared = true">Share</button>
      <a slot="top" href="#more">More</a>
    </xvp-player>`,
  )
  await expect.poll(() => state(page)).toBe('paused')
  await expect(page.getByRole('link', { name: 'More' })).toBeVisible()
  const share = page.getByRole('button', { name: 'Share' })
  const full = await page.locator('#full').boundingBox()
  const box = await share.boundingBox()
  expect(Math.abs(box.y + box.height / 2 - full.y - full.height / 2)).toBeLessThan(2)
  await share.click()
  expect(await page.evaluate(() => window.shared)).toBe(true)
  expect(await state(page)).toBe('paused')
  const style = (selector, name) =>
    page.locator(selector).evaluate((part, key) => getComputedStyle(part)[key], name)
  expect(await style('#play', 'color')).toBe('rgb(4, 5, 6)')
  expect(await style('#played', 'backgroundColor')).toBe('rgb(1, 2, 3)')
  expect(await style('xvp-player', 'borderTopLeftRadius')).toBe('9px')
  // A button that the page took away takes its key along.
  await page.keyboard.press('m')
  expect(await ask(page, (player) => player.muted)).toBe(false)
})

test('without controls the page brings its own', async ({ page }) => {
  await place(
    page,
    `<xvp-player nocontrols src="${host.url}/a.mp4"></xvp-player><button>Play</button>`,
  )
  await expect.poll(() => state(page)).toBe('paused')
  for (const id of ['start', 'play', 'settings', 'timeline', 'full'])
    await expect(page.locator('#' + id)).toBeHidden()
  await page.locator('xvp-player').click()
  await page.keyboard.press('k')
  expect(await state(page)).toBe('paused')
  await page.evaluate(() => {
    const player = document.querySelector('xvp-player')
    document.querySelector('button').onclick = () => player.play()
  })
  await page.getByRole('button', { name: 'Play', exact: true }).click()
  await expect.poll(() => state(page)).toBe('playing')
  await ask(page, (player) => (player.currentTime = 40))
  await expect.poll(() => ask(page, (player) => player.currentTime)).toBeGreaterThan(40)
  await ask(page, (player) => player.pause())
  await expect.poll(() => state(page)).toBe('paused')
  expect((await heard(page, 'statechange')).map((event) => event.state)).toEqual(
    expect.arrayContaining(['loading', 'playing', 'paused']),
  )
})

test('a stream that nobody controls costs a few looks a second, and its texts are on time', async ({
  page,
}) => {
  streamRoutes(host.routes)
  // A line every 0.4 seconds, and none in every second of them.
  const time = (seconds) => '00:00:' + seconds.toFixed(3).padStart(6, '0')
  const cues = Array.from({ length: 20 }, (_, i) => [0.8 * i, 0.8 * i + 0.4])
  host.routes.set('/quick.vtt', (_, res) =>
    res.end(
      'WEBVTT\n\n' + cues.map(([from, to]) => `${time(from)} --> ${time(to)}\nx\n`).join('\n'),
    ),
  )
  await place(page, '', () => {
    window.frames = 0
    const request = window.requestAnimationFrame.bind(window)
    window.requestAnimationFrame = (run) => {
      window.frames++
      return request(run)
    }
  })
  const track = `<track default src="${host.url}/quick.vtt" />`
  await page.evaluate(
    ([url, inner]) => {
      document.querySelector('main').innerHTML =
        `<xvp-player muted nocontrols src="${url}/master.m3u8">${inner}</xvp-player>`
      const player = document.querySelector('xvp-player')
      window.times = []
      window.changes = []
      player.addEventListener('timeupdate', () => window.times.push(performance.now()))
      player.addEventListener('cuechange', () =>
        window.changes.push(player.shadowRoot.querySelector('video').currentTime),
      )
      player.play()
    },
    [host.url, track],
  )
  const now = () => ask(page, (player) => player.currentTime)
  await expect.poll(() => state(page)).toBe('playing')
  await expect(page.locator('#stage')).toHaveClass(/idle/)
  const before = await page.evaluate(() => {
    window.times = []
    window.changes = []
    return window.frames
  })
  const from = await now()
  await expect.poll(now, { timeout: 15000 }).toBeGreaterThan(from + 4)
  const [frames, times, changes] = await page.evaluate(() => [
    window.frames,
    window.times,
    window.changes,
  ])
  // It would be 240 or more with a look for each refresh of the display.
  expect(frames - before).toBeLessThan(60)
  // A clock still hears four times a second.
  expect(times.length).toBeGreaterThan(10)
  // Every change comes at a border of a line, and never before it.
  expect(changes.length).toBeGreaterThan(7)
  const late = changes.map((at) => at % 0.4)
  expect(late.toSorted((a, b) => a - b)[Math.floor(late.length / 2)]).toBeLessThan(0.06)
})

test('a stream that waits for the network costs a few looks a second', async ({ page }) => {
  streamRoutes(host.routes)
  // The server goes silent after four seconds.
  for (const path of host.routes.keys())
    if (/^\/vod\d+\.ts$/.test(path) && !/^\/vod[01]\.ts$/.test(path))
      host.routes.set(path, () => {})
  // Wherever the picture stops, the next line is near.
  const time = (hundredths) => '00:0' + (hundredths / 100).toFixed(3)
  const cues = Array.from({ length: 200 }, (_, i) => `${time(300 + i)} --> ${time(301 + i)}\nx\n`)
  host.routes.set('/dense.vtt', (_, res) => res.end('WEBVTT\n\n' + cues.join('\n')))
  await place(
    page,
    `<xvp-player muted autoplay nocontrols src="${host.url}/vod.m3u8">` +
      `<track default src="${host.url}/dense.vtt" /></xvp-player>`,
    () => {
      window.frames = 0
      const request = window.requestAnimationFrame.bind(window)
      window.requestAnimationFrame = (run) => {
        window.frames++
        return request(run)
      }
    },
  )
  // It can also wait for a moment at the start.
  await expect
    .poll(() => ask(page, (player) => player.currentTime), { timeout: 15000 })
    .toBeGreaterThan(3)
  await expect.poll(() => state(page)).toBe('buffering')
  const frames = await page.evaluate(async () => {
    const before = window.frames
    await new Promise((done) => setTimeout(done, 1500))
    return window.frames - before
  })
  expect(await state(page)).toBe('buffering')
  // It would be 90 with a look for each refresh of the display.
  expect(frames).toBeLessThan(20)
})

test('keys act where the page wants them', async ({ page }) => {
  await place(page, `<input /><xvp-player src="${host.url}/a.mp4"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('paused')
  const time = () => ask(page, (player) => player.currentTime)
  const keys = (value) => ask(page, (player, to) => player.setAttribute('keys', to), value)
  await page.keyboard.press('l')
  expect(await time()).toBe(0)
  await ask(page, (player) => player.focus())
  await page.keyboard.press('l')
  await expect.poll(time).toBe(10)
  await keys('page')
  await page.evaluate(() => document.activeElement.blur())
  await page.keyboard.press('l')
  await expect.poll(time).toBe(20)
  // What someone writes stays text.
  await page.getByRole('textbox').press('l')
  await expect(page.getByRole('textbox')).toHaveValue('l')
  expect(await time()).toBe(20)
  await keys('none')
  await ask(page, (player) => player.focus())
  await page.keyboard.press('l')
  expect(await time()).toBe(20)
})

/** Press a button with the keyboard. It goes away, and the keys still control the player. */
async function pressAway(page, id) {
  const button = page.locator(`${id}:enabled:visible`)
  await expect(button).toHaveCount(1)
  await button.press('Enter')
  await expect(button).toHaveCount(0)
  await expect(page.locator('#play')).toBeFocused()
  await expect(page.locator('#play')).toBeVisible()
  await expect(page.locator('#play')).toHaveAccessibleName('Pause')
  await page.keyboard.press('k')
  await expect.poll(() => state(page)).toBe('paused')
}

test('the focus moves on from a button that goes away', async ({ page }) => {
  await place(
    page,
    `<input /><xvp-player autoplay src="${host.url}/a.mp4"></xvp-player>`,
    // Safari 17.0 does not have it.
    () => delete Element.prototype.checkVisibility,
  )
  await pressAway(page, '#unmute')
  await ask(page, ({ player }) =>
    player.navigation.setMarkers([{ kind: 'intro', start: 0, end: 30 }]),
  )
  await page.keyboard.press('k')
  await pressAway(page, '#skip-marker')
  await ask(
    page,
    (player, url) => {
      player.open([{ source: url + '/a.mp4' }, { source: url + '/b.mp4' }])
      player.play()
    },
    host.url,
  )
  await pressAway(page, '#next')
  await pressAway(page, '#previous')

  // A click gives the keys to the player, and not to a button.
  await page.locator('#next').click()
  await expect(page.locator('#next')).toBeDisabled()
  await expect(page.locator('#stage')).toBeFocused()
  // Focus elsewhere on the page stays there.
  await page.getByRole('textbox').focus()
  await ask(page, ({ player }) => player.queue.previous())
  await expect(page.locator('#previous')).toBeDisabled()
  await expect(page.getByRole('textbox')).toBeFocused()
})

test('the focus moves on from LIVE', async ({ page }) => {
  streamRoutes(host.routes)
  await place(page, `<xvp-player preload="auto" src="${host.url}/rewind.m3u8"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('paused')
  const slider = page.locator('#seek')
  await expect.poll(() => slider.evaluate((input) => input.valueAsNumber)).toBeGreaterThan(20)
  await slider.press('Home')
  await expect(page.locator('#go-live')).toBeEnabled()
  await pressAway(page, '#go-live')
})

test('of two players only one is heard', async ({ page }) => {
  const player = (path) => `<xvp-player src="${host.url}/${path}.mp4"></xvp-player>`
  await place(page, player('a') + player('b'))
  const [first, second] = [0, 1].map((index) => page.locator('xvp-player').nth(index))
  const now = (which) => which.evaluate((element) => element.state)
  await expect.poll(() => now(first)).toBe('paused')
  await first.locator('#start').click()
  await expect.poll(() => now(first)).toBe('playing')
  await second.scrollIntoViewIfNeeded()
  await expect.poll(() => now(second)).toBe('paused')
  await second.locator('#start').click()
  await expect.poll(() => now(second)).toBe('playing')
  await expect.poll(() => now(first)).toBe('paused')
  // A silent one disturbs nobody.
  await first.evaluate((element) => {
    element.muted = true
    element.play()
  })
  await expect.poll(() => now(first)).toBe('playing')
  expect(await now(second)).toBe('playing')
})

test('it plays on while it moves, and stops when it leaves', async ({ page }) => {
  await place(page, `<xvp-player src="${host.url}/a.mp4"></xvp-player><aside></aside>`)
  await page.locator('#start').click()
  await expect.poll(() => state(page)).toBe('playing')
  await ask(page, (player) => {
    window.engine = player.player
    document.querySelector('aside').append(player)
  })
  await page.waitForTimeout(300)
  expect(await state(page)).toBe('playing')
  expect(await ask(page, (player) => player.player === window.engine)).toBe(true)
  await ask(page, (player) => {
    window.gone = player
    player.remove()
  })
  await expect.poll(() => page.evaluate(() => window.gone.state)).toBe('idle')
  expect(await page.evaluate(() => window.engine.playback.state)).not.toBe('playing')
  // It can come back.
  await page.evaluate(() => document.querySelector('main').append(window.gone))
  await expect.poll(() => state(page)).toBe('paused')
  await page.locator('#start').click()
  await expect.poll(() => state(page)).toBe('playing')
})

test('a video that starts by itself is silent until someone wants the sound', async ({ page }) => {
  await place(page, `<xvp-player autoplay loop src="${host.url}/clip.mp4"></xvp-player>`)
  await page.waitForTimeout(800)
  await expect.poll(() => state(page)).toBe('playing')
  expect(await ask(page, (player) => player.muted)).toBe(true)
  const unmute = page.locator('#unmute')
  await expect(unmute).toBeVisible()
  // The controls come with the pointer. The button stays where it is.
  const there = await unmute.boundingBox()
  await page.locator('#stage').hover({ position: { x: 300, y: 200 } })
  await expect(page.locator('#play')).toBeVisible()
  expect(await unmute.boundingBox()).toEqual(there)
  await unmute.click()
  await expect(unmute).toBeHidden()
  expect(await ask(page, (player) => player.muted)).toBe(false)
  await expect.poll(() => state(page)).toBe('playing')
  // It plays again and again.
  await ask(page, (player) => (player.currentTime = 3.5))
  await expect.poll(() => ask(page, (player) => player.currentTime)).toBeLessThan(2)
  await expect.poll(() => state(page)).toBe('playing')
  expect(await page.evaluate(() => Object.keys(localStorage))).not.toContain('xvp-player')
})

test('a page can lower the volume to zero and raise it again', async ({ page }) => {
  await place(page, `<xvp-player preload="auto" src="${host.url}/a.mp4"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('paused')
  const sound = () =>
    ask(page, ({ muted, player }) => [muted, player.muted, Math.round(player.volume * 100)])
  const set = (values) => ask(page, (player, next) => void Object.assign(player, next), values)
  await set({ volume: 0 })
  await expect.poll(async () => (await sound()).slice(0, 2)).toEqual([true, true])
  await set({ volume: 0.5 })
  await expect.poll(sound).toEqual([false, false, 50])
  // Silence that the page asked for stays.
  await set({ muted: true })
  await set({ volume: 0 })
  await set({ volume: 0.3 })
  await expect.poll(sound).toEqual([true, true, 30])
  await set({ muted: false })
  await expect.poll(sound).toEqual([false, false, 30])
})

/** A page of which the browser knows no press until the first real one. Safari forgets one after a
 * few seconds, and a file that somebody drops is none. */
function unpressed() {
  const earlier = navigator.vendor.startsWith('Apple')
  let pressed = false
  addEventListener('pointerdown', () => (pressed = true), true)
  Object.defineProperty(navigator, 'userActivation', {
    value: {
      get isActive() {
        return pressed
      },
      get hasBeenActive() {
        return pressed || earlier
      },
    },
  })
}

test('a title that a page starts without a press plays, and a button brings the sound', async ({
  page,
}) => {
  await place(page, '<xvp-player></xvp-player>', unpressed)
  await ask(
    page,
    (player, url) => {
      player.open(url)
      player.play()
    },
    host.url + '/clip.mp4',
  )
  await expect.poll(() => state(page)).toBe('playing')
  await expect.poll(() => ask(page, (player) => player.currentTime)).toBeGreaterThan(0.3)
  expect(await ask(page, (player) => player.muted)).toBe(true)
  await page.locator('#unmute').click()
  await expect(page.locator('#unmute')).toBeHidden()
  expect(await ask(page, (player) => player.muted)).toBe(false)
  await expect.poll(() => state(page)).toBe('playing')
  // From now on there is sound at once.
  await ask(
    page,
    (player, url) => {
      player.open(url)
      player.play()
    },
    host.url + '/a.mp4',
  )
  await expect.poll(() => state(page)).toBe('playing')
  expect(await ask(page, (player) => player.muted)).toBe(false)
})

test('the sound of the page starts beside the engine, and a stream needs no audio context', async ({
  page,
}) => {
  streamRoutes(host.routes)
  await page.addInitScript(() => {
    window.made = []
    for (const name of ['Audio', 'AudioContext'])
      window[name] = new Proxy(window[name], {
        construct(target, details) {
          window.made.push([name, Boolean(document.querySelector('xvp-player')?.player)])
          return Reflect.construct(target, details)
        },
      })
  })
  await place(page, `<xvp-player muted autoplay src="${host.url}/master.m3u8"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('playing')
  // One silent sample, before there is a player. It loads, and nobody plays it.
  expect(await page.evaluate(() => window.made)).toEqual([['Audio', false]])
})

test('play() answers as a video element does, and so do the events', async ({ page }) => {
  const names = ['play', 'waiting', 'playing', 'pause', 'seeking', 'seeked', 'loadedmetadata']
  await place(page, `<xvp-player></xvp-player>`)
  const run = (work) =>
    ask(
      page,
      async (player, [code, url, types]) => {
        const log = []
        const note = ({ type }) => log.push(type)
        for (const type of types) player.addEventListener(type, note)
        const answer = (promise) =>
          promise.then(
            () => 'resolved while ' + player.state,
            (error) => error.name,
          )
        try {
          return {
            got: await new Function('player', 'url', 'answer', code)(player, url, answer),
            log,
          }
        } finally {
          for (const type of types) player.removeEventListener(type, note)
        }
      },
      [`return (${work})(player, url, answer)`, host.url, [...names, 'ended', 'progress']],
    )
  // It can wait for a title. Muted, any browser lets it start.
  const first = await run(async (player, url, answer) => {
    player.muted = true
    const started = answer(player.play())
    player.open(url + '/clip.mp4')
    return started
  })
  expect(first.got).toBe('resolved while playing')
  const order = first.log.filter((type) => type !== 'progress')
  expect(order).toEqual(['play', 'waiting', 'loadedmetadata', 'playing'])
  expect(first.log).toContain('progress')

  const third = await run(async (player, url, answer) => {
    const event = (type) =>
      new Promise((done) => player.addEventListener(type, done, { once: true }))
    player.pause()
    const seeked = event('seeked')
    player.currentTime = 1
    const { detail } = await seeked
    const paused = answer(player.play())
    player.pause()
    const ended = event('ended')
    player.play()
    player.currentTime = 3.5
    await ended
    return [Math.round(detail.currentTime), await paused, player.paused]
  })
  expect(third.got).toEqual([1, 'AbortError', true])
  const last = third.log.filter((type) => type !== 'progress')
  expect(last.slice(0, 3)).toEqual(['pause', 'seeking', 'seeked'])
  expect(last.slice(-2)).toEqual(['pause', 'ended'])
  expect(last.filter((type) => type === 'seeking')).toHaveLength(2)
  expect(last.filter((type) => type === 'seeked')).toHaveLength(2)

  const missing = await run(async (player, url, answer) => {
    player.open(url + '/missing')
    const failed = await answer(player.play())
    player.open(url + '/clip.mp4')
    const replaced = answer(player.play())
    player.open(url + '/a.mp4')
    return [failed, await replaced]
  })
  expect(missing.got).toEqual(['XvpError', 'AbortError'])
})

for (const [name, path] of [
  ['file', '/clip.mp4'],
  ['stream', '/master.m3u8'],
])
  test(`whoever goes back from the end of a ${name} goes on watching`, async ({ page }) => {
    serveStream()
    await place(page, `<xvp-player muted src="${host.url}${path}"></xvp-player>`)
    const reach = (wanted) => expect.poll(() => state(page)).toBe(wanted)
    const finish = async () => {
      await ask(page, async ({ player }) => {
        await player.play()
        player.seek(player.playback.duration - 0.4)
      })
      await reach('ended')
    }
    const time = () => ask(page, (player) => player.currentTime)
    await reach('paused')
    await finish()
    await ask(page, ({ player }) => player.seek(0.5))
    await reach('playing')
    await expect.poll(time).toBeGreaterThan(0.8)
    expect(await time()).toBeLessThan(3)
    // Who has paused there stays paused.
    await finish()
    await ask(page, ({ player }) => {
      player.pause()
      player.seek(0.5)
    })
    await page.waitForTimeout(500)
    expect(await state(page)).toBe('paused')
    expect(await time()).toBeCloseTo(0.5, 1)
    // The browser has nothing to pause in a file that XVP draws itself.
    if (name === 'file') return
    // Also if the browser paused it, such as with a key for media.
    await ask(page, ({ player }) => player.play())
    await reach('playing')
    await ask(page, (element) => element.shadowRoot.querySelector('video').pause())
    await reach('paused')
    await ask(page, ({ player }) => player.seek(player.playback.duration))
    await page.waitForTimeout(500)
    await ask(page, ({ player }) => player.seek(0.5))
    await page.waitForTimeout(500)
    expect(await state(page)).toBe('paused')
  })

test('play() rejects where the browser wants a press first', async ({ page }) => {
  streamRoutes(host.routes)
  await place(page, '<xvp-player id="empty"></xvp-player>', (url) => {
    window.answers = []
    setTimeout(async () => {
      const player = await document.querySelector('xvp-player').ready
      for (const path of ['/clip.mp4', '/master.m3u8']) {
        await player.open(url + path)
        const states = []
        const stop = player.on('statechange', (event) => states.push(event.state))
        const answer = await player.play().then(
          () => 'plays',
          (error) => error.name,
        )
        stop()
        window.answers.push([answer, player.playback.state, states.includes('playing')])
      }
    })
  })
  // A question from outside would count as a press.
  await page.waitForTimeout(3000)
  expect(await page.evaluate(() => window.answers)).toEqual([
    ['NotAllowedError', 'paused', false],
    ['NotAllowedError', 'paused', false],
  ])
})

test('a song without a press waits for one', async ({ page }) => {
  await place(page, '<xvp-player></xvp-player>', unpressed)
  const answer = await ask(
    page,
    (player, seconds) => {
      // A quiet tone.
      const rate = 8000
      const wave = new DataView(new ArrayBuffer(44 + rate * seconds * 2))
      const text = (at, word) => [...word].forEach((c, i) => wave.setUint8(at + i, c.charCodeAt()))
      text(0, 'RIFF')
      wave.setUint32(4, wave.byteLength - 8, true)
      text(8, 'WAVEfmt ')
      wave.setUint32(16, 16, true)
      wave.setUint16(20, 1, true)
      wave.setUint16(22, 1, true)
      wave.setUint32(24, rate, true)
      wave.setUint32(28, rate * 2, true)
      wave.setUint16(32, 2, true)
      wave.setUint16(34, 16, true)
      text(36, 'data')
      wave.setUint32(40, wave.byteLength - 44, true)
      for (let i = 0; i < rate * seconds; i++)
        wave.setInt16(44 + i * 2, 300 * Math.sin(i / 3), true)
      player.open(new File([wave], 'Tone.wav', { type: 'audio/wav' }))
      return player.play().then(
        () => 'plays',
        (error) => [error.name, player.state, player.muted, player.currentTime],
      )
    },
    10,
  )
  expect(answer).toEqual(['NotAllowedError', 'paused', false, 0])
  await expect.poll(() => state(page)).toBe('paused')
  await expect(page.locator('#unmute')).toBeHidden()
  expect(await ask(page, (player) => [player.muted, player.currentTime])).toEqual([false, 0])
  await page.locator('#play').click()
  await expect.poll(() => state(page)).toBe('playing')
  await expect.poll(() => ask(page, (player) => player.currentTime)).toBeGreaterThan(0.3)
})

test('a keyboard can change and reset the subtitle look at 320 pixels', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 })
  await place(
    page,
    '<xvp-player remember style="width:320px" preload="auto" src="' +
      host.url +
      '/clip.mp4">' +
      '<track kind="subtitles" srclang="en" label="English" src="' +
      host.url +
      '/en.vtt"/>' +
      '</xvp-player>',
  )
  await expect.poll(() => state(page)).toBe('paused')
  const menu = page.getByRole('menu')
  const change = async (label, count, value) => {
    await page.locator('#settings').press('Enter')
    await menu.getByRole('menuitem', { name: /^Subtitles/ }).press('Enter')
    await expect(menu.getByRole('menuitemcheckbox', { name: 'Look of the file' })).toHaveCount(0)
    await menu.getByRole('menuitem', { name: label }).press('Enter')
    if (count) {
      await expect(menu.getByRole('menuitemradio')).toHaveCount(count)
      await menu.getByRole('menuitemradio', { name: value }).press('Enter')
    }
  }
  await change(/^Color/, 8, 'Cyan')
  const overlay = page.locator('[data-xvp-captions]')
  const preview = overlay.getByText('Subtitles')
  await expect(preview).toBeVisible()
  await expect(preview).toHaveCSS('color', 'rgb(0, 255, 255)')
  await expect(preview).toHaveAttribute('aria-hidden', 'true')
  await change(/^Background color/, 8, 'Blue')
  await change(/^Background strength/, 4, 'Solid')
  await change(/^Font/, 4, 'Monospaced')
  await change(/^Edge/, 3, 'Outline')
  await page.reload()
  await expect.poll(() => state(page)).toBe('paused')
  await page.locator('#play').press('c')
  const cue = overlay.getByText('Hello')
  await expect(cue).toHaveCSS('color', 'rgb(0, 255, 255)')
  await expect(cue).toHaveCSS('background-color', 'rgb(0, 0, 255)')
  await expect(cue).toHaveCSS('font-family', /monospace/)
  await expect(cue).not.toHaveCSS('text-shadow', 'none')
  await change(/^Reset/)
  await expect(cue).toHaveCSS('color', 'rgb(255, 255, 255)')
  await expect(cue).toHaveCSS('background-color', 'rgba(0, 0, 0, 0.8)')
  await expect(cue).toHaveCSS('text-shadow', 'none')
  await expect(cue).not.toHaveCSS('font-family', /monospace/)
})

test('ASS styles survive size and title changes until turned off', async ({ page }) => {
  const script = readFileSync('testdata/Styled.ass', 'utf8')
    .replace('\\an8', '\\an7\\bord2\\shad3\\3c&H0000FF&')
    .replace('320,40', '20,40')
  host.routes.set('/styled.ass', (_, res) => res.writeHead(200).end(script))
  await place(
    page,
    '<xvp-player preload="auto" src="' +
      host.url +
      '/clip.mp4">' +
      '<track default kind="subtitles" srclang="en" src="' +
      host.url +
      '/styled.ass"/>' +
      '</xvp-player>',
  )
  const line = page.locator('[data-xvp-captions]').getByText('Yellow')
  const authored = async () => {
    await expect(line).toHaveCSS('color', 'rgb(255, 255, 0)')
    await expect(line).toHaveCSS('-webkit-text-stroke-color', 'rgb(255, 0, 0)')
    await expect(line).not.toHaveCSS('text-shadow', 'none')
    await expect.poll(async () => (await line.boundingBox()).x).toBeCloseTo(20, 0)
    await expect.poll(async () => (await line.boundingBox()).y).toBeCloseTo(40, 0)
  }
  await authored()
  await settings(page, /^Subtitles/)
  const menu = page.getByRole('menu')
  const look = menu.getByRole('menuitemcheckbox', { name: 'Look of the file' })
  await expect(look).toBeChecked()
  await menu.getByRole('menuitem', { name: 'Size + 100%' }).click()
  await authored()
  await page.keyboard.press('Escape')
  await ask(page, (element, src) => (element.src = src), host.url + '/clip.mp4?next')
  await expect.poll(() => state(page)).toBe('paused')
  await authored()
  await settings(page, /^Subtitles/)
  await look.click()
  await expect(look).not.toBeChecked()
  await expect(line).toHaveCSS('color', 'rgb(255, 255, 255)')
  await expect(line).toHaveCSS('-webkit-text-stroke-width', '0px')
  // A sign keeps its position even when the viewer chooses the lettering.
  await expect.poll(async () => (await line.boundingBox()).y).toBeCloseTo(40, 0)
  const size = await line.evaluate((node) => parseFloat(getComputedStyle(node).fontSize))
  expect(size).toBeCloseTo(640 * 0.0255 * 1.25, 1)
})

test('ASS animation follows the media clock, delay and rewind', async ({ page }) => {
  const script = readFileSync('testdata/Styled.ass', 'utf8').replace(
    '\\pos(320,40)}Yellow',
    '\\move(100,40,500,40,0,2000)\\fad(1000,500)\\t(0,2000,\\fscx140\\frz20)\\kf100}Yel{\\ko50}low',
  )
  await place(page, '<xvp-player preload="auto" src="' + host.url + '/clip.mp4"></xvp-player>')
  await expect.poll(() => state(page)).toBe('paused')
  await ask(page, ({ player }, text) => player.subtitles.load(text), script)
  const seek = (time) => ask(page, ({ player }, value) => player.seek(value), time)
  const line = page.locator('[data-xvp-captions]').getByText('Yellow', { exact: true })
  const halfway = async () => {
    await expect(line).toHaveCSS('opacity', '0.5')
    await expect(line.locator('span').first()).toHaveCSS('background-image', /gradient.*50%/)
    await expect(line.locator('span').last()).toHaveCSS('-webkit-text-stroke-width', '0px')
    const cue = await ask(page, ({ player }) =>
      player.playback.activeCues.find((c) => c.text === 'Yellow'),
    )
    expect(cue.x).toBeCloseTo(200 / 640)
    expect(cue.appearance.scale).toEqual([1.1, 1])
    expect(cue.appearance.rotation).toBeCloseTo(5)
    expect(await line.evaluate((node) => node.style.transform)).toContain('rotate(-5deg)')
  }
  await seek(0.5)
  await halfway()
  await seek(1.5)
  await expect(line).toHaveCSS('opacity', '1')
  await expect(line.locator('span').first()).toHaveCSS('background-image', 'none')
  await ask(page, ({ player }) => player.subtitles.setDelay(1))
  await halfway()
  await ask(page, ({ player }) => player.subtitles.setDelay(0))
  await seek(0.5)
  await halfway()
  await ask(page, ({ player }) => player.subtitles.setStyle({ authored: false }))
  await expect(line).toHaveCSS('opacity', '1')
  await expect(line).toHaveCSS('transform', 'none')
  await expect(line.locator('span')).toHaveCount(0)
})

test('ASS inline colors preserve opacity and respect viewer choices', async ({ page }) => {
  const script = readFileSync('testdata/Styled.ass', 'utf8').replace(
    'Yellow',
    '{\\1a&H80&}Yellow {\\1c&H0000FF&}red',
  )
  await place(page, '<xvp-player preload="auto" src="' + host.url + '/clip.mp4"></xvp-player>')
  await expect.poll(() => state(page)).toBe('paused')
  await ask(page, ({ player }, text) => player.subtitles.load(text), script)
  const overlay = page.locator('[data-xvp-captions]')
  const yellow = overlay.getByText('Yellow')
  const red = overlay.getByText('red', { exact: true })
  await expect(yellow).toHaveCSS('color', 'rgba(255, 255, 0, 0.498)')
  await expect(red).toHaveCSS('color', 'rgba(255, 0, 0, 0.498)')
  await ask(page, ({ player }) => player.subtitles.setStyle({ color: 'lime', authored: true }))
  await expect(yellow).toHaveCSS('color', 'rgb(0, 255, 0)')
  await expect(red).toHaveCSS('color', 'rgb(0, 255, 0)')
  await ask(page, ({ player }) => player.subtitles.setStyle({ authored: false }))
  await expect(overlay.getByText('Yellow red')).toHaveCSS('color', 'rgb(255, 255, 255)')
  await expect(red).toHaveCount(0)
})

test('speaker colors survive nested styles until the viewer sets a color', async ({ page }) => {
  await place(page, '<xvp-player preload="auto" src="' + host.url + '/clip.mp4"></xvp-player>')
  await expect.poll(() => state(page)).toBe('paused')
  await ask(page, ({ player }) =>
    player.subtitles.load('WEBVTT\n\n00:00.000 --> 00:04.000\n🎵 <c.cyan><i>One</i> Two</c> Three'),
  )
  const line = page.locator('[data-xvp-captions] span').first()
  await expect(line).toHaveText('🎵 One Two Three')
  await expect(line.locator('i')).toHaveCSS('color', 'rgb(0, 255, 255)')
  await expect(line).toHaveCSS('color', 'rgb(255, 255, 255)')
  await ask(page, ({ player }) => player.subtitles.setStyle({ color: 'red' }))
  await expect(line.locator('i')).toHaveCSS('color', 'rgb(255, 0, 0)')
  await ask(page, ({ player }) => player.subtitles.setStyle({}))
  await expect(line.locator('i')).toHaveCSS('color', 'rgb(0, 255, 255)')
})

test('a stream and a file share two lines each in either order', async ({ page }) => {
  serveStream()
  const german = 'Sie schlafen\nund träumen'
  const english = 'They sleep, and\nthey dream'
  host.routes.set('/de.vtt', (_, res) =>
    res
      .writeHead(200, { 'Content-Type': 'text/vtt' })
      .end('WEBVTT\n\n00:04.000 --> 00:07.000\n' + german),
  )
  await place(
    page,
    '<xvp-player preload="auto" start="5" src="' +
      host.url +
      '/master.m3u8">' +
      '<track kind="subtitles" srclang="de" label="Deutsch" src="' +
      host.url +
      '/de.vtt"/>' +
      '</xvp-player>',
  )
  await expect.poll(() => state(page)).toBe('paused')
  const cc = page.locator('#cc')
  const pick = async (name, second = false) => {
    await cc.click()
    if (second) {
      await page.getByRole('menuitem', { name: /^Second language/ }).click()
      await expect(page.getByRole('menuitemradio')).toHaveCount(2)
    }
    await page.getByRole('menuitemradio', { name, exact: true }).click()
    await page.keyboard.press('Escape')
  }
  const cues = () =>
    ask(page, ({ player }) =>
      player.playback.activeCues.map((cue) => [cue.text, Boolean(cue.secondary)]),
    )
  await pick('English')
  await expect.poll(cues).toEqual([[english, false]])
  await pick('Deutsch', true)
  const both = [
    [english, false],
    [german, true],
  ]
  await expect.poll(cues).toEqual(both)
  const overlay = page.locator('[data-xvp-captions]')
  const lines = await overlay.locator('span').evaluateAll((spans) =>
    spans.map((span) => ({
      ...span.getBoundingClientRect().toJSON(),
      size: parseFloat(getComputedStyle(span).fontSize),
    })),
  )
  expect(lines[1].bottom).toBeLessThanOrEqual(lines[0].top)
  expect(lines[1].size).toBeLessThan(lines[0].size)
  await cc.click()
  await page.getByRole('menuitemcheckbox', { name: 'Read by screen readers' }).click()
  await page.keyboard.press('Escape')
  const speech = overlay.locator('[data-xvp-announcements]')
  await expect(speech).toHaveText(english)
  await cc.press('Control+c')
  await expect.poll(cues).toEqual(both)
  await cc.press('c')
  await expect.poll(cues).toEqual([])
  await cc.press('c')
  await expect.poll(cues).toEqual(both)
  await pick('Deutsch')
  await expect.poll(cues).toEqual([[german, false]])
  await pick('English', true)
  await expect.poll(cues).toEqual([
    [german, false],
    [english, true],
  ])
  await expect(speech).toHaveText(german)
  await cc.press('c')
  await expect.poll(cues).toEqual([])
  await cc.press('c')
  await expect.poll(cues).toEqual([
    [german, false],
    [english, true],
  ])
})

test('the words of an alien are on from the start, and others once the viewer wants them', async ({
  page,
}) => {
  serveStream()
  const text = (name, language, forced) =>
    `#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="words",NAME="${name}",LANGUAGE="${language}",` +
    `AUTOSELECT=YES,FORCED=${forced},URI="words.m3u8"\n`
  const master = readFileSync('testdata/stream/master.m3u8', 'utf8').replace(
    /#EXT-X-MEDIA:TYPE=SUBTITLES.*\n/,
    text('Français', 'fra', 'NO') +
      text('Aliens in French', 'fra', 'YES') +
      text('Aliens', 'eng', 'YES') +
      text('English', 'eng', 'NO'),
  )
  for (const name of ['/film.m3u8', '/next.m3u8'])
    host.routes.set(name, (_, res) => res.setHeader('Content-Type', PLAYLIST).end(master))
  await place(page, `<xvp-player src="${host.url}/film.m3u8" preload="auto"></xvp-player>`)
  const shown = () =>
    ask(page, ({ player }) => {
      const { list, selected } = player?.subtitles ?? {}
      return list?.find(({ index }) => index === selected)?.label
    })
  await expect.poll(shown).toBe('Aliens')
  const cc = page.locator('#cc')
  await expect(cc).toHaveAttribute('aria-pressed', 'false')
  // The key turns on what the viewer reads, and off all but these.
  await page.locator('#play').press('c')
  await expect.poll(shown).toBe('English')
  await expect(cc).toHaveAttribute('aria-pressed', 'true')
  await page.locator('#play').press('c')
  await expect.poll(shown).toBe('Aliens')
  // It remembers another choice, and the menu turns off everything.
  const menu = page.getByRole('menu')
  const pick = async (name) => {
    await cc.click()
    await menu.getByRole('menuitemradio', { name, exact: true }).click()
    await page.keyboard.press('Escape')
  }
  await pick('Français')
  await expect.poll(shown).toBe('Français')
  await page.locator('#play').press('c')
  await expect.poll(shown).toBe('Aliens')
  await page.locator('#play').press('c')
  await expect.poll(shown).toBe('Français')
  await pick('Off')
  await expect.poll(shown).toBe(undefined)
  // The next title begins with those for everybody again.
  await ask(page, (player, src) => player.setAttribute('src', src), host.url + '/next.m3u8')
  await expect.poll(shown).toBe('Aliens')
  const preferred = (languages, forced) =>
    ask(page, ({ player }, args) => player.subtitles.preferred(...args)?.label, [languages, forced])
  expect(await preferred(['de', 'fr-CA', 'en'])).toBe('Français')
  expect(await preferred(['en-GB'])).toBe('English')
  expect(await preferred(['de'])).toBe(undefined)
  // Those of the sound, whatever the viewer reads.
  expect(await preferred(['fr'], true)).toBe('Aliens')

  // The forced track can also be the primary language of a pair.
  await ask(
    page,
    (player, src) => {
      const track = document.createElement('track')
      track.src = src
      track.label = 'English file'
      track.srclang = 'en'
      player.append(track)
    },
    host.url + '/en.vtt',
  )
  await cc.click()
  await menu.getByRole('menuitem', { name: /^Second language/ }).click()
  await menu.getByRole('menuitemradio', { name: 'English file' }).click()
  await page.keyboard.press('Escape')
  const line = page.locator('[data-xvp-captions]').getByText('Hello')
  await expect(line).toBeVisible()
  await expect(cc).toHaveAttribute('aria-pressed', 'true')
  await cc.press('c')
  await expect(line).toHaveCount(0)
  await expect.poll(shown).toBe('Aliens')
  await cc.press('c')
  await expect(line).toBeVisible()
  await expect.poll(shown).toBe('Aliens')
})

test('the menus say which tracks a machine made and which are translated', async ({ page }) => {
  serveStream()
  const master = readFileSync('testdata/stream/master.m3u8', 'utf8')
  const track = (kind, name, notes) => {
    const [line] = master.match(new RegExp(`#EXT-X-MEDIA:TYPE=${kind}.*\n`))
    const named = line.replace(/NAME="[^"]*"/, `NAME="${name}"`)
    return named.replace('\n', notes ? `,CHARACTERISTICS="${notes}"\n` : '\n')
  }
  const [made, translated] = ['public.machine-generated', 'public.translation']
  const text = master
    .replace(
      /(#EXT-X-MEDIA:TYPE=AUDIO.*\n)+/,
      track('AUDIO', 'English') +
        track('AUDIO', 'Deutsch', `${made},${translated}`).replace('DEFAULT=YES', 'DEFAULT=NO'),
    )
    .replace(
      /#EXT-X-MEDIA:TYPE=SUBTITLES.*\n/,
      track('SUBTITLES', 'English', made) +
        track('SUBTITLES', 'French (translation)', translated) +
        track('SUBTITLES', 'Español'),
    )
  host.routes.set('/film.m3u8', (_, res) => res.setHeader('Content-Type', PLAYLIST).end(text))
  await place(page, `<xvp-player src="${host.url}/film.m3u8" preload="auto"></xvp-player>`)
  await expect.poll(() => state(page)).toBe('paused')
  await settings(page, 'Sound')
  const rows = page.locator('#menu').getByRole('menuitemradio')
  await expect(rows.filter({ hasText: /English|Deutsch/ })).toHaveText([
    'English',
    'Deutsch (Auto-generated, Translation)',
  ])
  await page.keyboard.press('Escape')
  await page.locator('#cc').click()
  await expect(rows.filter({ hasText: /English|French|Español/ })).toHaveText([
    'English (Auto-generated)',
    // The name says it already.
    'French (translation)',
    'Español',
  ])
})

test('a player far down the page waits until it comes near', async ({ page }) => {
  await place(
    page,
    `<div style="height: 5000px"></div><xvp-player src="${host.url}/a.mp4"></xvp-player>`,
  )
  await page.waitForTimeout(500)
  expect(films()).toEqual([])
  await page.locator('xvp-player').scrollIntoViewIfNeeded()
  await expect.poll(() => state(page)).toBe('paused')
  expect(films()).toEqual(['/a.mp4'])
})

test('on a phone the first touch plays, and nothing small is in the way', async ({ browser }) => {
  const page = await browser.newPage({ hasTouch: true, viewport: { width: 390, height: 760 } })
  await prepare(page)
  try {
    await place(
      page,
      `<style>xvp-player { width: 100% }</style>
      <xvp-player src="${host.url}/a.mp4" poster="${picture}"></xvp-player>`,
    )
    const start = page.getByRole('button', { name: 'Play video' })
    const { width, height } = await start.boundingBox()
    expect(Math.min(width, height)).toBeGreaterThanOrEqual(56)
    await expect(page.locator('#controls')).toBeHidden()
    await start.tap()
    await expect.poll(() => state(page)).toBe('playing')
    await expect(page.locator('#play')).toBeVisible()
    // The large buttons stand around the middle.
    const [stage, play, back, forward] = await Promise.all(
      ['stage', 'play', 'back-ten', 'forward-ten'].map((id) =>
        page.locator('#' + id).boundingBox(),
      ),
    )
    expect(play.x + play.width / 2).toBeCloseTo(stage.width / 2, 0)
    expect(back.x + back.width).toBeLessThanOrEqual(play.x)
    expect(forward.x).toBeGreaterThanOrEqual(play.x + play.width)
  } finally {
    await page.close()
  }
})

test('buttons, volume, focus and subtitles stay visible in a contrast theme', async ({
  page,
  browserName,
}) => {
  test.skip(browserName === 'webkit', 'WebKit does not emulate contrast themes.')
  await place(
    page,
    `<xvp-player src="${host.url}/a.mp4" preload="auto"><track kind="subtitles" srclang="en" label="English" src="${host.url}/en.vtt" default /></xvp-player>`,
  )
  await expect.poll(() => state(page)).toBe('paused')
  await expect(page.locator('#cc')).toHaveAttribute('aria-pressed', 'true')
  await ask(page, (player) => (player.volume = 0.5))
  expect(
    await page.locator('#play').evaluate((el) => {
      const { backgroundColor, borderTopWidth } = getComputedStyle(el)
      return [backgroundColor, borderTopWidth]
    }),
  ).toEqual(['rgba(0, 0, 0, 0)', '0px'])

  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ forcedColors: 'active', colorScheme })
    await expect
      .poll(() =>
        page.evaluate(() => {
          const { backgroundColor, color, borderTopStyle } = getComputedStyle(part('#play'))
          return (
            !/^rgba\(.*,\s*0\)$/.test(backgroundColor) &&
            backgroundColor !== color &&
            borderTopStyle !== 'none'
          )
        }),
      )
      .toBe(true)

    const shot = await loadImage(await page.locator('#volume').screenshot({ scale: 'css' }))
    const ctx = createCanvas(shot.width, shot.height).getContext('2d')
    ctx.drawImage(shot, 0, 0)
    const pixel = (x, y) => ctx.getImageData(x, y, 1, 1).data.slice(0, 3).join(',')
    const mid = Math.floor(shot.height / 2)
    const bg = pixel(0, 0)
    const filled = pixel(Math.floor(shot.width * 0.2), mid)
    const rest = pixel(Math.floor(shot.width * 0.8), mid)
    expect(filled, `${colorScheme} volume filled`).not.toBe(bg)
    expect(rest, `${colorScheme} volume unfilled`).not.toBe(bg)
    expect(filled, `${colorScheme} volume split`).not.toBe(rest)

    const ccOn = await page.evaluate(() => {
      const cc = getComputedStyle(part('#cc'))
      const box = getComputedStyle(part('#cc svg path:first-child'))
      const lines = getComputedStyle(part('#cc svg path + path'))
      return {
        bg: cc.backgroundColor,
        lines: box.fill === 'none' && lines.stroke === cc.color,
      }
    })
    expect(ccOn.lines, `${colorScheme} subtitle icon`).toBe(true)
    await page.locator('#play').press('c')
    await expect(page.locator('#cc')).toHaveAttribute('aria-pressed', 'false')
    // The pointer on the button may not look like subtitles that are on.
    await page.locator('#cc').hover()
    const off = await page.locator('#cc').evaluate(async (el) => {
      await Promise.all(el.getAnimations().map(({ finished }) => finished))
      return getComputedStyle(el).backgroundColor
    })
    expect(off, `${colorScheme} subtitles off`).not.toBe(ccOn.bg)
    await page.locator('#play').press('c')
    await expect(page.locator('#cc')).toHaveAttribute('aria-pressed', 'true')

    await page.locator('#stage').focus()
    await page.keyboard.press('Tab')
    await page.keyboard.press('Tab')
    const seek = await page.evaluate(() => {
      const thumb = getComputedStyle(part('#rail i'))
      const bar = getComputedStyle(part('#bottom')).backgroundColor
      return [part('#seek').matches(':focus-visible'), thumb.outlineStyle, thumb.outlineColor, bar]
    })
    expect(seek[0]).toBe(true)
    expect(seek[1]).not.toBe('none')
    expect(seek[2], `${colorScheme} seek focus`).not.toBe(seek[3])
    await page.keyboard.press('Tab')
    const play = await page.evaluate(() => {
      const style = getComputedStyle(part('#play'))
      return [part('#play').matches(':focus-visible'), style.outlineStyle, style.outlineColor]
    })
    expect(play[0]).toBe(true)
    expect(play[1]).not.toBe('none')
    expect(play[2], `${colorScheme} play focus`).not.toBe(seek[3])
  }
})
