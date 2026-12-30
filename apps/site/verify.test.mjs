import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { runtime } from './lib/runtime.mjs'
import { sponsors } from './data/people.mjs'
import { qualities } from './media.mjs'
import { hasMarkdown } from './lib/plain.mjs'
import { local } from './origin.mjs'

const origin = local
async function html(path) {
  const response = await fetch(origin + path)
  assert.equal(response.status, 200, path)
  return response.text()
}

test('local pages, links, artwork, and fragment targets resolve', async () => {
  const seen = new Set()
  for (const file of readdirSync('dist', { recursive: true })) {
    const path = '/' + file
    if (path.endsWith('/index.html')) {
      const url = path.slice(0, -'index.html'.length)
      const page = await html(url)
      assert.equal(page.match(/<h1>/g)?.length, 1, url)
      for (const [image] of page.matchAll(/<img\s[^>]+>/g))
        assert.ok(image.includes('draggable="false"'), url + ' ' + image)
      for (const [, value] of page.matchAll(/(?:href|src)="([^"]+)"/g)) {
        const link = new URL(value, origin + url)
        if (link.origin !== origin || seen.has(link.href)) continue
        seen.add(link.href)
        const response = await fetch(link, { method: link.hash ? 'GET' : 'HEAD' })
        assert.equal(response.status, 200, link.href)
        if (link.hash)
          assert.ok((await response.text()).includes('id="' + link.hash.slice(1) + '"'), link.href)
      }
    } else if (/\.(svg|png)$/.test(file)) {
      assert.equal((await fetch(origin + path, { method: 'HEAD' })).status, 200, path)
    }
  }
})

test('error routes keep their status, navigation and recovery actions', async () => {
  for (const [path, status, title] of [
    ['/unknown-page/', 404, 'Page not found'],
    ['/500/', 500, 'Server error'],
  ]) {
    const response = await fetch(origin + path)
    assert.equal(response.status, status)
    const page = await response.text()
    assert.ok(page.includes(`<h1>${title}</h1>`))
    assert.match(page, /name="robots" content="noindex"/)
    assert.doesNotMatch(page, /rel="canonical"/)
    const actions = page.split('class="error-actions">')[1].split('</div>')[0]
    assert.match(actions, /href="\/"/)
    assert.ok(actions.includes(status === 500 ? 'href=""' : 'href="/docs/"'))
    assert.equal((await fetch(origin + path, { method: 'HEAD' })).status, status)
  }
})

test('the 500 page works when the asset binding fails', async (t) => {
  const { default: worker } = await import('./worker.js')
  const log = t.mock.method(console, 'error', () => {})
  const request = new Request(origin + '/docs/web/?example=1')
  for (const fetch of [
    async () => new Response('internal details', { status: 500 }),
    async () => {
      throw new Error('internal details')
    },
  ]) {
    const response = await worker.fetch(request, { ASSETS: { fetch } })
    assert.equal(response.status, 500)
    assert.equal(response.headers.get('cache-control'), 'no-store')
    const page = await response.text()
    assert.match(page, /<h1>Server error<\/h1>/)
    assert.doesNotMatch(page, /internal details|rel="stylesheet"|src="\//)
  }
  assert.equal(log.mock.callCount(), 1)
})

test('About holds the foundation statements, its lead and its sponsor', async () => {
  const about = await html('/about/')
  assert.match(about, /<dl class="brand-purpose"/)
  assert.doesNotMatch(
    await html('/guide/'),
    /brand-purpose|our mission|our vision|mission and vision/i,
  )
  for (const id of ['mission', 'vision', 'why', 'difference', 'sponsors', 'team', 'contact'])
    assert.ok(about.includes(`id="${id}"`), id)
  for (const [section, domain] of [
    ['sponsors', 'harflabs.com'],
    ['team', 'omaralbeik.com'],
  ]) {
    const profile = about.split(`<section id="${section}"`)[1].split('</section>')[0]
    assert.ok(profile.includes(`href="https://${domain}/"`), section)
  }
  // Each letter opens with its subject filled in.
  for (const [page, subject] of [[about, 'Joining the XVP Foundation team']]) {
    const letters = [...page.matchAll(/href="(mailto:[^"]+\?[^"]+)"/g)].map(([, to]) => new URL(to))
    const letter = letters.find((one) => one.searchParams.get('subject') === subject)
    assert.equal(letter?.pathname, 'hello@xvpfoundation.com', subject)
  }
})

test('Home and About list the same sponsors, with contributors only on About', async () => {
  for (const path of ['/', '/about/']) {
    const page = await html(path)
    if (path === '/')
      assert.doesNotMatch(page, /data-contributors|Contributors on GitHub|\/people\/\d+/)
    const invite = page.match(/<a class="button quiet" href="([^"]+)">Become a sponsor<\/a>/)
    assert.equal(invite?.[1], 'https://github.com/sponsors/xvpfoundation', path)
    const list = page.match(/<h3[^>]*>Sponsors<\/h3>\s*<ul class="people logos">([^]*?)<\/ul>/)
    assert.ok(list, path)
    assert.equal(list[1].match(/<li>/g)?.length, sponsors.length)
    for (const { name, url, image } of sponsors) {
      assert.ok(list[1].includes(`href="${url}" rel="sponsored noopener"`), name)
      assert.ok(list[1].includes(`src="${image}"`), name)
      assert.ok(list[1].includes(name))
    }
  }
  const home = await fetch(origin + '/')
  const etag = home.headers.get('etag')
  assert.ok(etag)
  assert.equal((await fetch(origin + '/', { headers: { 'If-None-Match': etag } })).status, 304)
})

test('contributors are links to GitHub with a picture from this site', async () => {
  const response = await fetch(origin + '/about/')
  // The list can change while the file does not.
  assert.equal(response.headers.get('etag'), null)
  const grid = (await response.text()).split('data-contributors>')[1].split('</ul>')[0]
  assert.match(grid, /href="https:\/\/github\.com\/omaralbeik"/)
  assert.doesNotMatch(grid, /githubusercontent|\[bot\]/)
  const [, picture] = grid.match(/src="(\/people\/\d+)"/)
  assert.match((await fetch(origin + picture)).headers.get('content-type'), /^image\//)
  assert.equal((await fetch(origin + '/people/1')).status, 404)
})

test('the pages for sponsors and contributors lead to their parts of About', async () => {
  for (const name of ['sponsors', 'contributors']) {
    const response = await fetch(`${origin}/${name}/`, { redirect: 'manual' })
    assert.equal(response.status, 301)
    assert.equal(response.headers.get('location'), `/about/#${name}`)
  }
})

test('a planned app is never offered as a download', async () => {
  const platforms = await html('/platforms/')
  const downloads = await html('/downloads/')
  const home = await html('/')
  for (const name of ['windows', 'linux']) {
    assert.ok(home.includes('href="/platforms/' + name + '/"'))
    const detail = await html('/platforms/' + name + '/')
    assert.match(detail, / is planned/)
    assert.ok(detail.includes('href="/platforms/roadmap/"'), name)
    const row = platforms.split(`<tr id="${name}"`)[1].split('</tr>')[0]
    const item = downloads.split(`<li id="${name}"`)[1].split('</li>')[0]
    assert.match(row, /Planned/)
    assert.match(item, /Planned/)
    for (const part of [row, item, detail.split('<main')[1].split('</main>')[0]])
      assert.doesNotMatch(part, /Download the|releases\/download|apps\.apple\.com/, name)
  }
})

test('every app and SDK comes from the releases page, and some from a registry too', async () => {
  const page = 'https://github.com/xvpfoundation/xvp/releases'
  for (const url of [
    '/downloads/',
    '/platforms/',
    '/platforms/macos/',
    '/docs/web/',
    '/docs/apple/',
    '/docs/android/',
  ])
    assert.ok((await html(url)).includes(`href="${page}"`), url)
  for (const url of [
    '/',
    '/downloads/',
    '/platforms/',
    '/docs/web/',
    '/docs/apple/',
    '/docs/android/',
  ])
    assert.doesNotMatch(await html(url), /apps\.apple\.com|central\.sonatype|npm install \./, url)
  for (const url of ['/downloads/', '/docs/web/'])
    assert.match(
      (await html(url)).replace(/<\/?span[^>]*>/g, ''),
      />npm install --save-exact xvp-web</,
      url,
    )
  const install = (await html('/platforms/macos/')).split('id="install"')[1].split('</section>')[0]
  assert.match(install, /<button [^>]*class="copy"[^>]*>Copy<\/button>/)
  assert.ok(
    install
      .replace(/<\/?span[^>]*>/g, '')
      .includes('<code>brew install --cask xvpfoundation/tap/xvp</code>'),
  )
})

test('apps in development link to their build instructions before the SDK', async () => {
  for (const id of ['ios', 'tvos', 'android']) {
    const page = await html(`/platforms/${id}/`)
    const intro = page.split('id="start"')[0]
    const guide = `https://github.com/xvpfoundation/xvp/blob/main/apps/${id}/README.md#run-it`
    assert.ok(intro.includes('still in development'), id)
    assert.ok(intro.includes(`href="${guide}"`), id)
    assert.ok(intro.includes('>View releases</a>'), id)
  }
})

test('the Mac page downloads the latest disk image and keeps release notes available', async () => {
  const page = await html('/platforms/macos/')
  const releases = 'https://github.com/xvpfoundation/xvp/releases'
  const dmg = releases + '/latest/download/XVP-macOS.dmg'
  assert.equal(page.split('href="' + dmg + '"').length - 1, 1)
  assert.ok(page.includes('href="' + releases + '"'))
  assert.ok(page.includes('href="' + releases + '/latest"'))
})

test('Apple formats name the reader and decoder that worked without FFmpeg', () => {
  const { groups } = JSON.parse(readFileSync('data/formats.json', 'utf8'))
  const formats = groups.flatMap(({ items }) => items)
  const rows = readFileSync('src/formats-without-ffmpeg.csv', 'utf8').trim().split('\n')
  for (const [file, names] of [
    ['mkv-h264-aac.mkv', ['Matroska']],
    ['avi-mpeg4-mp3.avi', ['AVI', 'MPEG-4 Part 2']],
    ['avi-mjpeg-pcm.avi', ['AVI', 'Motion JPEG']],
    ['webm-vp9-opus.webm', ['WebM', 'VP9', 'Opus']],
  ]) {
    const plays = rows.filter((row) => row.split(',')[1] === file && row.endsWith(',1,1'))
    assert.ok(plays.length, file)
    for (const row of plays) {
      const platform = { macos: 'macOS', ios: 'iOS', tvos: 'tvOS' }[row.split(',')[0]]
      if (!platform) continue
      for (const [index, name] of names.entries()) {
        const { by, except } = formats.find((item) => item.name === name)
        assert.equal(
          except?.[platform] ?? by[1],
          index ? 'system' : 'xvp-rust',
          platform + ' ' + name,
        )
      }
    }
  }
})

test('the Mac page lists supported extensions and places accessibility with the app controls', async () => {
  const page = await html('/platforms/macos/')
  const { groups } = JSON.parse(readFileSync('data/formats.json', 'utf8'))
  const endings = (planned) =>
    new Set(
      groups.flatMap(({ items }) =>
        items
          .filter(({ support }) => (support[2] === 'p') === planned)
          .flatMap(({ ends }) => ends ?? []),
      ),
    )
  const all = endings(false)
  const shown = new Set([...page.matchAll(/data-extension="([^"]+)"/g)].map((match) => match[1]))
  assert.ok(shown.has('sup'), 'Blu-ray subtitle files')
  for (const end of all) assert.ok(shown.has(end), end)
  for (const end of endings(true)) if (!all.has(end)) assert.ok(!shown.has(end), end)
  const sections = [...page.matchAll(/<section [^>]*id="([^"]+)"/g)].map((match) => match[1])
  const keys = sections.indexOf('use')
  assert.deepEqual(sections.slice(keys, keys + 5), [
    'use',
    'accessibility',
    'install',
    'measured',
    'start',
  ])
  const accessibility = page.split('id="accessibility"')[1].split('</section>')[0]
  for (const term of ['Accessibility', 'VoiceOver', 'Switch Control', 'Reduce Motion'])
    assert.ok(accessibility.includes(term), term)
})

test('visitors can try playback without installing anything', async () => {
  for (const url of ['/platforms/', '/platforms/web/', '/downloads/', '/docs/', '/formats/'])
    assert.ok(
      (await html(url)).includes('href="https://xvp.app/" target="_blank" rel="noopener"'),
      url,
    )
  for (const url of ['/downloads/', '/docs/'])
    assert.ok((await html(url)).includes('href="/articles/how-video-works/#compare"'), url)
})

test('Web SDK selectors match elements in the companion HTML example', async () => {
  const page = await html('/docs/web/')
  const sample = (name) =>
    page
      .split(`aria-label="${name}"><code>`)[1]
      .split('</code>')[0]
      .replace(/<[^>]+>/g, '')
      .replaceAll('&quot;', '"')
  const markup = sample('index.html')
  const selectors = [...sample('main.js').matchAll(/querySelector\('#([\w-]+)'\)/g)]
  assert.ok(selectors.length)
  for (const [, id] of selectors) assert.ok(markup.includes('id="' + id + '"'), id)
})

test('a change to Wasm alone keeps the last page playable through a clean build', async (t) => {
  const temp = mkdtempSync(join(tmpdir(), 'xvp-runtime-'))
  t.after(() => rmSync(temp, { recursive: true, force: true }))
  const sdk = temp + '/source'
  mkdirSync(sdk + '/assets', { recursive: true })
  for (const file of ['player.js', 'index.js', 'assets/worker.js', 'assets/movie.wasm'])
    writeFileSync(sdk + '/' + file, file)
  const first = await runtime(sdk, temp + '/one', false)
  first.write()
  writeFileSync(sdk + '/assets/movie.wasm', 'new')
  t.mock.method(globalThis, 'fetch', async (address) => {
    const url = new URL(address)
    assert.equal(url.origin, 'https://xvpfoundation.com')
    return new Response(readFileSync(temp + '/one' + url.pathname))
  })
  const out = temp + '/two'
  const next = await runtime(sdk, out, true)
  assert.notEqual(first.root, next.root)
  next.write()
  const same = await runtime(sdk, out, false)
  assert.equal(next.root, same.root)
  rmSync(out, { recursive: true })
  same.write()
  assert.equal(readFileSync(out + first.root + '/assets/movie.wasm', 'utf8'), 'assets/movie.wasm')
  assert.equal(readFileSync(out + next.root + '/assets/movie.wasm', 'utf8'), 'new')
  writeFileSync(temp + '/one' + first.root + '/assets/worker.js', 'mismatched')
  await assert.rejects(runtime(sdk, out, true), /revision does not match/)
})

test('the homepage loads the matching SDK even with an older module in cache', async () => {
  const page = await html('/')
  const [, map] = /<script type="importmap">(.*?)<\/script>/.exec(page) ?? []
  assert.ok(map && page.indexOf(map) < page.indexOf('<script type="module"'))
  const { current, previous } = JSON.parse(readFileSync('dist/sdk/runtime.json'))
  const files = [
    'index.js',
    'player.js',
    ...readdirSync('dist/sdk/assets').map((file) => 'assets/' + file),
  ].sort()
  assert.deepEqual(current.files, files)
  for (const entry of [current, previous].filter(Boolean)) {
    const root = '/sdk/build/' + entry.id
    const hash = createHash('sha256')
    for (const file of entry.files) {
      const response = await fetch(origin + root + '/' + file)
      assert.equal(response.status, 200, file)
      if (file.endsWith('.wasm'))
        assert.match(response.headers.get('content-type'), /application\/wasm/)
      const bytes = Buffer.from(await response.arrayBuffer())
      if (entry === current) assert.ok(bytes.equals(readFileSync('dist/sdk/' + file)), file)
      hash.update(file).update('\0').update(createHash('sha256').update(bytes).digest())
    }
    assert.equal(hash.digest('hex'), entry.id)
  }
  const root = '/sdk/build/' + current.id
  assert.ok(page.includes('src="' + root + '/player.js"'))
  for (const address of ['/platforms/web/', '/articles/how-video-works/'])
    assert.ok(
      (await html(address)).includes('<script type="importmap">' + map + '</script>'),
      address,
    )
  assert.equal(JSON.parse(map).imports['/sdk/index.js'], root + '/index.js')
  assert.match(
    readFileSync('dist/_headers', 'utf8'),
    /\/sdk\/build\/\*\n  Cache-Control: public, max-age=31536000, immutable/,
  )
})

test('homepage ships the managed SDK, matching codec assets and notices', async () => {
  const page = await html('/')
  assert.doesNotMatch(page, /<video\b/)
  const files = ['index.js', 'player.js', 'LICENSE', 'RUST-NOTICES.txt']
  for (const dir of ['assets', 'codecs']) {
    for (const file of readdirSync('../../dist-web/' + dir)) files.push(dir + '/' + file)
  }
  for (const file of files) {
    const response = await fetch(origin + '/sdk/' + file)
    if (file.endsWith('.wasm'))
      assert.match(response.headers.get('content-type'), /application\/wasm/)
    assert.ok(
      Buffer.from(await response.arrayBuffer()).equals(readFileSync('../../dist-web/' + file)),
      file,
    )
  }
})

test('homepage has the finished player with every sample size, and works without it', async () => {
  const page = await html('/')
  assert.match(page, /<script type="module" src="\/sdk\/build\/[a-f0-9]{64}\/player\.js"/)
  const [, player] = page.split(/<xvp-player\b/)
  const markup = player.split('</xvp-player>')[0]
  const sources = [...markup.matchAll(/<source src="([^"]+)" height="(\d+)">/g)]
  assert.deepEqual(
    sources.map(([, src, height]) => [src, Number(height)]),
    qualities.map(({ file, height }) => ['/' + file, height]),
  )
  // The picture shows before any script runs, and the video opens without one.
  assert.match(markup, /<picture slot="poster">/)
  const [, offered] = /<noscript>.*?href="(\/[^"]+\.mp4)"/s.exec(page) ?? []
  assert.ok(sources.some(([, src]) => src === offered))
  const ids = [...page.matchAll(/\sid="([^"]+)"/g)].map(([, id]) => id)
  assert.equal(new Set(ids).size, ids.length, 'An id is used twice')
})

test('homepage previews cover the whole sample and lie inside their sheet', async () => {
  const response = await fetch(origin + '/previews.vtt')
  assert.equal(response.status, 200)
  const [head, ...cues] = (await response.text()).trim().split('\n\n')
  assert.equal(head, 'WEBVTT')
  const image = await fetch(origin + '/seek.jpg')
  assert.match(image.headers.get('content-type'), /image\/jpeg/)
  const sheet = Buffer.from(await image.arrayBuffer())
  assert.deepEqual(sheet, readFileSync('dist/seek.jpg'))
  // The frame header of a JPEG has its size.
  let at = 2
  while (![0xc0, 0xc2].includes(sheet[at + 1])) at += 2 + sheet.readUInt16BE(at + 2)
  const [height, width] = [sheet.readUInt16BE(at + 5), sheet.readUInt16BE(at + 7)]
  let end = 0
  const seconds = (time) => time.split(':').reduce((sum, part) => sum * 60 + Number(part), 0)
  for (const cue of cues) {
    const [times, target] = cue.split('\n')
    const [from, to] = times.split(' --> ').map(seconds)
    const [, ...box] = /^seek\.jpg#xywh=(\d+),(\d+),(\d+),(\d+)$/.exec(target)
    const [x, y, w, h] = box.map(Number)
    assert.equal(from, end)
    assert.ok(x + w <= width && y + h <= height, target)
    end = to
  }
  assert.equal(end, 60)
})

test('a cached range can only be completed with the same film', async () => {
  const file = 'night-signal-360.mp4'
  const url = origin + '/' + file
  const tag = (await fetch(url, { method: 'HEAD' })).headers.get('ETag')
  assert.match(tag, /^".+"$/)
  const film = readFileSync('dist/' + file)
  for (const version of ['"old"', 'W/' + tag, tag]) {
    const response = await fetch(url, { headers: { Range: 'bytes=0-999', 'If-Range': version } })
    const current = version === tag
    assert.equal(response.status, current ? 206 : 200)
    assert.equal(
      response.headers.get('Content-Range'),
      current ? `bytes 0-999/${film.length}` : null,
    )
    assert.deepEqual(
      Buffer.from(await response.arrayBuffer()),
      current ? film.subarray(0, 1000) : film,
    )
  }
})

test('film serves correct bytes for seeks and rejects invalid offsets', async () => {
  for (const { file } of qualities) {
    const film = readFileSync('dist/' + file)
    assert.ok(film.length < 25 * 1024 * 1024)
    const request = (range) => fetch(origin + '/' + file, { headers: { Range: 'bytes=' + range } })
    for (const [range, start, end] of [
      ['1000-1099', 1000, 1099],
      ['-30', film.length - 30, film.length - 1],
    ]) {
      const response = await request(range)
      assert.equal(response.status, 206)
      assert.equal(response.headers.get('Content-Range'), `bytes ${start}-${end}/${film.length}`)
      assert.deepEqual(Buffer.from(await response.arrayBuffer()), film.subarray(start, end + 1))
    }
    assert.equal((await request(film.length + '-')).status, 416)
  }
})

test('interactive article keeps all chapters, terms, and downloadable resources', async () => {
  const path = '/articles/how-video-works/'
  const article = await html(path)
  assert.equal(article.match(/<section id="/g)?.length, 12)
  assert.equal(article.match(/id="def-/g)?.length, 631)
  assert.ok(article.includes('href="/articles/"'))
  assert.ok((await html('/articles/')).includes('href="' + path + '"'))
  assert.ok((await html('/')).includes('href="/articles/"'))
  const reader = await fetch(origin + path + 'reader.js')
  assert.ok((await reader.text()).includes("import('/sdk/index.js')"))
  for (const file of [
    'notices.txt',
    'codecs/ffmpeg-9.0.3.tar.xz',
    'codecs/dav1d-1.5.4.tar.xz',
    'codecs/source.tar.gz',
  ]) {
    assert.ok(article.includes('href="/sdk/' + file + '" download'), file)
  }
  const notices = await (await fetch(origin + '/sdk/notices.txt')).text()
  for (const file of ['LICENSE', 'RUST-NOTICES.txt', 'codecs/license.txt', 'codecs/dav1d.txt']) {
    assert.ok(notices.includes(readFileSync('../../dist-web/' + file, 'utf8')), file)
  }
  const files = [
    ...['h264-aac', 'h264-ac3', 'part2-aac', 'part2-ac3'].map((name) => 'clips/' + name + '.mp4'),
    'frames/packets.bin',
  ]
  for (const file of files) {
    const response = await fetch(origin + path + file)
    assert.equal(response.status, 200, file)
    const actual = Buffer.from(await response.arrayBuffer())
    assert.ok(actual.equals(readFileSync('src' + path + file)), file)
  }
})

test('all pages share one header, one footer and one stylesheet', () => {
  const part = (page, tag, name) =>
    page.match(new RegExp(`<${tag} class="${name}">[^]*?</${tag}>`))?.[0]
  // These pages belong to a section that is not in their address.
  const elsewhere = {
    guide: '/about/',
    articles: '/news/',
    formats: '/platforms/features/',
  }
  let header, footer
  for (const file of readdirSync('dist', { recursive: true })) {
    if (!file.endsWith('.html')) continue
    const page = readFileSync('dist/' + file, 'utf8')
    const plain = (markup) => markup?.replaceAll(/ aria-current="\w+"|<i class="here"><\/i>/g, '')
    const banner = part(page, 'header', 'site-header')
    const end = part(page, 'footer', 'site-footer')
    header ??= plain(banner)
    footer ??= plain(end)
    assert.ok(banner && end, file)
    assert.equal(plain(banner), header, file)
    assert.equal(plain(end), footer, file)
    assert.ok(/ href="\/site\.css\?v=\w{10}"/.test(page), file)
    assert.doesNotMatch(page, /href="\/(tokens|styles|controls|mobile|home)\.css"/, file)
    assert.match(page, /<a class="skip" href="#main">/, file)
    assert.equal(page.match(/<main id="main"/g)?.length, 1, file)
    for (const [select] of page.matchAll(/<select\b[^>]*>/g)) {
      // The player brings its own style and label.
      if (select.includes('id="rate"')) continue
      assert.ok(select.includes('aria-label=') || /id="[^"]+"/.test(select), file)
    }
    // The header marks the section that a page is in, at most once.
    const marked = [...banner.matchAll(/href="([^"]+)" aria-current="(\w+)"/g)]
    assert.ok(marked.length <= 1, file)
    const path = '/' + file.replace(/index\.html$/, '')
    for (const [, url, kind] of marked) {
      assert.ok((elsewhere[path.split('/')[1]] ?? path).startsWith(url), file)
      assert.equal(kind, path === url ? 'page' : 'true', file)
    }
    // A page two levels down names the page above it.
    const trail = page.match(/class="trail">([^]*?)<\/(?:div|p)>/)?.[1]
    if (trail) assert.match(trail, /<a href="\/[^"]+">/, file)
  }
  for (const url of [
    'https://github.com/xvpfoundation/xvp',
    'https://x.com/xvpfoundation',
    'https://www.linkedin.com/company/xvpfoundation/',
    'mailto:hello@xvpfoundation.com',
  ])
    assert.ok(footer.includes(`href="${url}"`), url)
})

test('the index beside a long page and the one above it have the same entries', async () => {
  for (const path of ['/docs/web/', '/docs/apple/', '/docs/android/']) {
    const page = await html(path)
    const lists = [
      ...page.matchAll(/<nav class="contents" aria-label="On this page">([^]*?)<\/nav>/g),
    ].map(([, list]) => [...list.matchAll(/href="#([^"]+)"/g)].map(([, id]) => id))
    assert.equal(lists.length, 2, path)
    assert.ok(lists[0].length > 8, path)
    assert.deepEqual(lists[0], lists[1], path)
    for (const id of lists[0]) assert.ok(page.includes(`id="${id}"`), path + '#' + id)
  }
})

test('all seven platforms have the same order and requirements everywhere', async () => {
  const ids = ['web', 'macos', 'ios', 'tvos', 'android', 'windows', 'linux']
  const home = await html('/')
  const platforms = await html('/platforms/')
  const downloads = await html('/downloads/')
  const links = home.match(/<ul class="screens">[^]*?<\/ul>/)[0]
  assert.deepEqual(
    [...links.matchAll(/href="\/platforms\/([^"/]+)\/"/g)].map((m) => m[1]),
    // The two that are planned share a row, which leads to the plan.
    [...ids.slice(0, 5), 'roadmap'],
  )
  assert.deepEqual(
    [...platforms.matchAll(/<tr id="(\w+)"/g)].map((m) => m[1]),
    ids,
  )
  const offered = [...downloads.matchAll(/<li id="(\w+)">\s*<h3>/g)].map((m) => m[1])
  assert.deepEqual(offered, ids)
  for (const id of ids) {
    const page = await html('/platforms/' + id + '/')
    assert.ok(page.includes(`href="/platforms/${id}/" aria-current="page"`), id)
    for (const links of [
      page.split('<nav class="switch"')[1].split('</nav>')[0],
      page.split('<footer')[1],
    ])
      assert.deepEqual(
        [...links.matchAll(/href="\/platforms\/(\w+)\/"/g)]
          .map((m) => m[1])
          .filter((name) => ids.includes(name)),
        ids,
        id,
      )
    for (const list of [platforms, downloads])
      assert.ok(list.includes('href="/platforms/' + id + '/"'), id)
    // A number such as 17.4 or 8 is the oldest system that a player runs on.
    const row = platforms.split(`<tr id="${id}"`)[1].split('</tr>')[0]
    const oldest = row.match(/data-label="Runs on">[^<]*?(\d[\d.]*)/)?.[1]
    if (!oldest) continue
    const item = downloads.split(`<li id="${id}"`)[1].split('</li>')[0]
    for (const [place, text] of [
      ['downloads', item],
      ['page', page],
      ['home', links],
    ])
      assert.ok(text.includes(oldest), `${id} needs ${oldest}, but ${place} does not say so`)
  }
})

test('every code sample has a name, a copy button and keyboard scrolling', async () => {
  for (const slug of ['', 'web/', 'apple/', 'android/']) {
    const page = await html('/docs/' + slug)
    const samples = page.split(/<div class="code(?: bare)?">/).slice(1)
    assert.ok(samples.length >= 3, slug)
    for (const sample of samples) {
      assert.match(sample, /<button type="button" class="copy"[^>]* hidden>Copy/)
      const name = sample.match(/<pre tabindex="0" aria-label="([^"]+)"><code>/)?.[1]
      assert.ok(name, slug + sample.slice(0, 200))
    }
    if (!slug) continue
    for (const step of ['requirements', 'install', 'embed', 'controls', 'troubleshooting', 'build'])
      assert.ok(page.includes(`id="${step}"`), slug + '#' + step)
  }
})

test('the list of articles leads to every chapter of the long one', async () => {
  const index = await html('/articles/')
  const article = await html('/articles/how-video-works/')
  const chapters = [...article.matchAll(/<section id="([^"]+)"/g)].map((m) => m[1])
  assert.deepEqual(
    [...index.matchAll(/href="\/articles\/how-video-works\/#([^"]+)"/g)].map((m) => m[1]),
    chapters,
  )
  const docs = await html('/docs/')
  for (const sdk of ['web', 'apple', 'android'])
    assert.ok(docs.includes(`href="/docs/${sdk}/"`), sdk)
})

test('every article says when it was published, and the news lead to it', async () => {
  const index = await html('/articles/')
  const paths = new Set(
    [...index.matchAll(/href="(\/articles\/[^"#]+\/)"/g)].map(([, path]) => path),
  )
  assert.ok(paths.size > 1)
  const news = await html('/news/')
  for (const path of ['/articles/', ...paths]) assert.ok(news.includes(`href="${path}"`), path)
  for (const path of paths) {
    const page = await html(path)
    const byline = page.match(/<p class="byline">[^<]*<time datetime="([^"]+)">/)
    assert.ok(byline, path)
    assert.ok(page.includes(`"datePublished":"${byline[1]}"`), path)
    assert.ok(index.includes(`<time datetime="${byline[1]}">`), path)
  }
})

test('the news feed carries every post', async () => {
  const feed = await html('/news/feed.xml')
  const posts = readdirSync('content/news').filter((name) => name.endsWith('.md'))
  assert.equal(feed.match(/<entry>/g)?.length, posts.length)
  const index = await html('/news/')
  for (const name of posts) {
    const path = '/news/' + name.replace('.md', '/')
    assert.ok(feed.includes('https://xvpfoundation.com' + path), path)
    assert.ok(index.includes(`href="${path}"`), path)
  }
})

test('public routes share canonical URLs across search, social cards and discovery files', async () => {
  const site = 'https://xvpfoundation.com'
  const routes = readdirSync('dist', { recursive: true })
    .filter((file) => file.endsWith('index.html'))
    .map((file) => '/' + file.slice(0, -'index.html'.length))
    .sort()
  const sitemap = await html('/sitemap.xml')
  const llms = await html('/llms.txt')
  assert.ok((await html('/robots.txt')).includes('Sitemap: ' + site + '/sitemap.xml'))
  assert.deepEqual(
    [...sitemap.matchAll(/<loc>(.*?)<\/loc>/g)].map((m) => m[1]).sort(),
    routes
      .filter((path) => !/content="noindex"/.test(readFileSync(`dist${path}index.html`, 'utf8')))
      .map((path) => site + path)
      .sort(),
  )
  const images = new Set()
  for (const path of routes) {
    const page = await html(path)
    const url = site + path
    // A page of the reference shares the card of its guide, and its first page stands for all.
    const entry = /^\/docs\/\w+\/reference\/[^/]+\/(.*)$/.exec(path)
    // An older version of a reference stays on the site, but is not listed.
    if (!entry?.[1])
      assert.equal(
        llms.includes('](' + url + (hasMarkdown(path.slice(1, -1)) ? 'index.md)' : ')')),
        !/content="noindex"/.test(page),
        path,
      )
    assert.ok(page.includes('rel="canonical" href="' + url + '"'), path)
    assert.ok(page.includes('property="og:url" content="' + url + '"'), path)
    assert.ok(page.includes('name="twitter:card" content="summary_large_image"'), path)
    const graph = JSON.parse(page.match(/<script type="application\/ld\+json">(.*?)<\/script>/)[1])[
      '@graph'
    ]
    assert.equal(graph[0].url, url)
    assert.ok(graph.some((node) => node['@type'] === (path === '/' ? 'WebSite' : 'BreadcrumbList')))
    const image = graph[0].image
    assert.ok(image.startsWith(site + '/social/'))
    assert.ok(page.includes('property="og:image" content="' + image + '"'))
    assert.ok(page.includes('name="twitter:image" content="' + image + '"'))
    const alt = page.match(/property="og:image:alt" content="([^"]+)"/)?.[1]
    assert.ok(alt && alt.length <= 420, path)
    assert.ok(page.includes('name="twitter:image:alt" content="' + alt + '"'), path)
    assert.ok(page.includes('property="og:image:width" content="1200"'), path)
    assert.ok(page.includes('property="og:image:height" content="630"'), path)
    if (entry) {
      assert.equal(image, `${site}/social/docs-${path.split('/')[2]}.jpg`)
      continue
    }
    const response = await fetch(origin + new URL(image).pathname)
    assert.equal(response.status, 200, image)
    assert.equal(response.headers.get('content-type'), 'image/jpeg')
    const bytes = Buffer.from(await response.arrayBuffer())
    assert.ok(bytes.length <= 100_000, image + ' exceeds the 100 kB social card budget')
    const frame = bytes.indexOf(Buffer.from([0xff, 0xc0]))
    assert.ok(frame > 0, image)
    assert.equal(bytes.readUInt16BE(frame + 5), 630)
    assert.equal(bytes.readUInt16BE(frame + 7), 1200)
    images.add(image)
  }
  assert.equal(images.size, routes.filter((path) => !/\/reference\//.test(path)).length)
})

test('format comparison counts and tables match the recorded runs', async () => {
  const [, ...lines] = (await html('/formats.csv')).trim().split('\n')
  const runs = lines.map((row) => row.split(','))
  const files = [...new Set(runs.map((run) => run[1]))]
  const ran = new Set(runs.filter((run) => run[5] === 'XVP').map(([platform]) => platform))
  // Another player's runs wait in the download until XVP has been through the same test.
  const columns = [...new Set(runs.map((run) => run[0] + ',' + run[5]))]
    .map((key) => key.split(','))
    .filter(([platform]) => ran.has(platform))
  assert.ok(files.length >= 20)
  assert.ok(new Set(columns.map(([platform]) => platform)).size >= 2)
  // Count again from the download, apart from the pages' own arithmetic.
  const seen = (platform, file, player) => {
    const own = runs.filter((run) => run[0] === platform && run[1] === file && run[5] === player)
    assert.ok(own.length >= 1, [platform, file, player].join(' '))
    const every = (field) => own.every((run) => run[field] === '1')
    return every(7) && every(8)
      ? 'Picture and sound'
      : every(7)
        ? 'Picture only'
        : every(8)
          ? 'Sound only'
          : 'Does not play'
  }
  const count = ([platform, player]) =>
    files.filter((file) => seen(platform, file, player) === 'Picture and sound').length
  const ours = columns.filter(([, player]) => player === 'XVP').map(count)
  const best = Math.max(...columns.filter(([, player]) => player !== 'XVP').map(count))
  // The headline has to hold on every platform.
  const [least, most] = [Math.min(...ours), Math.max(...ours)]
  const said = least === files.length ? `${most} of ${files.length}` : `${least} to ${most}`
  const benchmarks = await html('/benchmarks/')
  const headline = benchmarks.split('id="formats-title"')[1].split('</p></div>')[0]
  assert.ok(headline.includes(`<strong>${said}</strong>`), said)
  assert.match(headline, new RegExp(`, with ${best}\\.`))
  // Where XVP has not run, the page says so and claims nothing.
  assert.equal(headline.includes('not run this test with the Android SDK yet'), !ran.has('android'))

  // The page about formats shows each of the files in each of the players.
  const table = (await html('/formats/')).match(/<table class="table test">[^]*?<\/table>/)[0]
  const rows = table.split('<tbody>')[1].split('</tbody>')[0].split('<tr>').slice(1)
  assert.equal(rows.length, files.length)
  const shown = [
    ['web', 'Native video'],
    ['web', 'Shaka Player'],
    ['web', 'Video.js'],
    ['macos', 'AVPlayer'],
    ['ios', 'AVPlayer'],
    ['android', 'ExoPlayer'],
  ].filter(([platform]) => ran.has(platform))
  // XVP has one column for all platforms where it did the same.
  const same = (platform) => files.map((file) => seen(platform, file, 'XVP')).join()
  const places = [...Map.groupBy(ran, same).values()]
  for (const [index, file] of files.entries()) {
    const cells = [...rows[index].matchAll(/class="visually-hidden">([^<]+)</g)].map((m) => m[1])
    assert.deepEqual(
      cells.slice(places.length),
      shown.map(([platform, player]) => seen(platform, file, player)),
      file,
    )
    for (const [column, platforms] of places.entries())
      for (const platform of platforms)
        assert.equal(cells[column], seen(platform, file, 'XVP'), `${platform} ${file}`)
  }
})

test('the feature table distinguishes a Blu-ray file from embedded picture tracks', async () => {
  const page = await html('/platforms/features/')
  const rows = Array.from(page.matchAll(/<tr role="row" data-row[^]*?<\/tr>/g), ([row]) => row)
  const find = (name) => {
    const row = rows.find((row) => row.includes(name))
    assert.ok(row, name)
    return row
  }
  const file = find('External Blu-ray subtitles (.sup)')
  assert.equal(file.match(/data-state="works"/g)?.length, 5)
  const tracks = find('PGS, DVD and DVB bitmap subtitles')
  assert.doesNotMatch(tracks, /separate files|separate subtitle files/)
  assert.match(tracks, /Live MPEG-TS streams do not show picture subtitles/)
  assert.match(find('Horizontal WebVTT cue positioning'), /data-on="android" data-state="works"/)
  assert.match(find('Manual audio delay'), /5 seconds/)
  assert.doesNotMatch(find('Simultaneous subtitle tracks'), /older XVPPlayer/)
})

test('the matrix distinguishes range validation from a browser cache retry', async () => {
  const page = await html('/platforms/features/')
  const rows = page.match(/<tr role="row" data-row[^]*?<\/tr>/g)
  const versions = rows.find((row) => row.includes('File version checks on HTTP ranges'))
  assert.ok(versions)
  assert.equal(versions.match(/data-state="limited"/g)?.length, 5)
  assert.match(versions, /data-for="web">[^]*?strong ETag[^]*?once[^]*?<\/dd>/)
  assert.match(
    rows.find((row) => row.includes('Scrub previews')),
    /DASH trick-mode/,
  )
  assert.match(
    rows.find((row) => row.includes('Low-latency HLS parts')),
    /rendition reports/,
  )
})

test('feature tables, platform counts and the roadmap match the feature data', async () => {
  const data = JSON.parse(readFileSync('features.json', 'utf8'))
  const names = ['Web', 'macOS', 'iOS', 'tvOS', 'Android']
  assert.deepEqual(names.toSorted(), data.platforms.toSorted())
  const cell = (row, name) => row[data.platforms.indexOf(name) + 1]
  const rows = data.sections.flatMap((section) => section.rows)
  const kind = (status) =>
    typeof status !== 'string'
      ? 'unchecked'
      : status === 'Yes'
        ? 'works'
        : status === 'Planned'
          ? 'planned'
          : 'limited'
  const text = (markup) =>
    markup
      .replace(/<dl>[^]*?<\/dl>/, '')
      .replace(/<[^>]+>/g, '')
      .trim()
  const features = await html('/platforms/features/')
  for (const section of data.sections) {
    const start = features.indexOf(`<section class="area" id="${section.id}"`)
    assert.ok(start > 0, section.id)
    const table = features.slice(start, features.indexOf('</table>', start))
    assert.deepEqual(
      Array.from(table.matchAll(/<th scope="row" role="rowheader">([^]*?)<\/th>/g), (m) =>
        text(m[1]),
      ),
      section.rows.map((row) => row[0]),
    )
    // An unconfirmed status is never shown as if it had been checked.
    assert.deepEqual(
      Array.from(table.matchAll(/<td [^>]*data-state="(\w+)">/g), (m) => m[1]),
      section.rows.flatMap((row) => names.map((name) => kind(cell(row, name)))),
      section.id,
    )
  }
  // Count again from the data, apart from the pages' own arithmetic.
  const works = names.map(
    (name) => rows.filter((row) => ['works', 'limited'].includes(kind(cell(row, name)))).length,
  )
  const mac = (await html('/platforms/macos/')).split('id="works"')[1].split('</section>')[0]
  assert.ok(mac.includes('<h2 id="works-title">This is just the start</h2>'))
  assert.ok(mac.includes(`${works[names.indexOf('macOS')]} of ${rows.length} features`))
  for (const page of [await html('/'), await html('/platforms/')])
    assert.deepEqual(
      Array.from(
        page.matchAll(/>(\d+) of (\d+)(?: features)?<(?=\/span><\/a>|span class="share")/g),
        (m) => [Number(m[1]), Number(m[2])],
      ),
      works.map((count) => [count, rows.length]),
    )
  const roadmap = await html('/platforms/roadmap/')
  const planned = rows.filter((row) => row.slice(1).includes('Planned'))
  const items = [
    ...roadmap.matchAll(/<li data-row[^>]*><span class="name">(.*?)<\/span>(.*?)<\/li>/g),
  ]
  assert.deepEqual(
    items.map((item) => item[1]),
    planned.map((row) => row[0]),
  )
  for (const [index, row] of planned.entries())
    assert.deepEqual(
      Array.from(items[index][2].matchAll(/class="where">([^<]+)</g), (m) => m[1]),
      names.filter((name) => cell(row, name) === 'Planned'),
      row[0],
    )
  assert.ok(roadmap.includes(`${planned.length} features planned`))
})
