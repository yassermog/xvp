import type { Playback, PlayerEvents, XvpPlayer } from '../sdk'
import { clock } from './clock'
import { readCues } from './cues'
import { address, face, h, hide, icon, write } from './dom'
import { Engine } from './engine'
import { Fullscreen } from './fullscreen'
import { explain } from './help'
import type { IconName } from './icons'
import { Idle } from './idle'
import { press, type Commands } from './keys'
import type { Level } from './level'
import { nameOf, type Media } from './media'
import { keep, recall } from './memory'
import { Menu } from './menu'
import type { XvpPlayerElement } from './player'
import { Settings } from './settings'
import { Song } from './song'
import { Statistics } from './statistics'
import { Subtitles, type Look } from './subtitles'
import { Surface, type Gestures } from './surface'
import { Timeline } from './timeline'
import { Tips } from './tips'
import { arrange, createView, squeeze, translate } from './view'
import { Words, type InterfaceWord } from './words'

const TOUCH = '(hover: none), (pointer: coarse)'
const MEMORY = 'xvp-player'
/** A black bar of this height below the picture has room for subtitles. */
const TALL = 90
const FORWARDED = [
  'timeupdate',
  'durationchange',
  'cuechange',
  'volumechange',
  'ratechange',
  'ended',
  'seeking',
  'seeked',
  'trackschange',
  'subtitleschange',
] as const satisfies (keyof PlayerEvents)[]

type Side = 'back' | 'forward' | 'middle'
type Memory = { volume: number; muted: boolean; look: Look; language?: string | null }

/** The player that can be heard. Two at once are only noise. */
let loudest: Media | undefined

/** Everything between the viewer and the player: it shows the state of the one, and passes on
 * what the other does. */
export class Interface {
  readonly view = createView()
  readonly settings: Settings
  readonly engine: Engine
  readonly subtitles: Subtitles
  private readonly timeline: Timeline
  private readonly statistics: Statistics
  private readonly song: Song
  private readonly menu: Menu
  private readonly full: Fullscreen
  private readonly idle: Idle
  private readonly tips: Tips
  private readonly commands: Commands
  private readonly touch = matchMedia(TOUCH)
  private readonly life = new AbortController()

  private words = new Words('en')
  private keys = 'inside'
  /** Whether the page brings its own controls. */
  private bare = false
  /** Whether the controls suit a thumb. */
  private thumb?: boolean
  /** Whether the viewer sees most of the player, and whether they are about to. */
  private visible = false
  private near = false
  /** Whether a start without the viewer had to be silent. */
  private silenced = false
  /** Whether a hidden page paused the video. */
  private waiting = false
  private hurried = false
  /** Whether the clock counts down. */
  private countdown = false
  private chapters?: readonly { start: number; title: string }[]
  /** The title whose files the player has asked for. */
  private gathered = -1
  private poster = ''
  /** The title whose first picture was there. */
  private revealed = -1
  /** What the viewer misses in this title, until they know. */
  private warning = ''
  private skipped = { side: '', until: 0, total: 0 }
  private count = 0
  private width = 0
  private height = 0
  private explaining?: number
  private growing?: number

  // What the last update knew, so that nothing changes twice.
  private told: Playback['state'] = 'idle'
  private willing = false
  private opened = false
  private flowing = ''
  private loaded = 0
  private known = -1
  private drawn = ''
  private moved = ''
  private named = ''
  private introduced = ''
  private due = 0
  private later?: number
  private frame = 0

  constructor(
    private readonly element: XvpPlayerElement,
    private readonly media: Media,
    private readonly level: Level,
    /** Name the element for assistive technology. */
    private readonly label: (name: string) => void,
  ) {
    const { view } = this
    const words = () => this.words
    const refresh = () => this.refresh()
    const tell = (message: string) => this.tell(message)
    this.engine = new Engine(view.screen, (player) => this.connect(player))
    this.song = new Song(view, media, refresh)
    this.subtitles = new Subtitles(view, media, words, tell, () => {
      this.remember()
      refresh()
    })
    this.timeline = new Timeline(view, media, words, () => {
      this.idle.show()
      this.renderTime()
    })
    this.statistics = new Statistics(view, media, words, refresh)
    this.settings = new Settings(media, this.subtitles, words, {
      edit: (items) => element.settings?.(items) ?? items,
      chapters: () => this.timeline.chapters,
      statistics: this.statistics,
      shortcuts: () => explain(view, this.words),
      save: () => void this.save(),
      tell,
      changed: refresh,
    })
    this.menu = new Menu(view, words, () => this.settings.root(), refresh)
    this.full = new Fullscreen(view.stage, {
      wide: () => {
        const { width = 0, height = 0 } = media.now ?? {}
        // Most pictures are, so do not wait for the first.
        return width > height || !height
      },
      follows: () => media.wanted && this.visible && !media.audioOnly && !this.bare,
      changed: refresh,
      failed: () => this.tell(this.words.transport.fullscreenUnavailable),
    })
    this.idle = new Idle(
      view.stage,
      () => this.busy,
      () => {
        this.tips.hide()
        this.refresh()
      },
    )
    this.tips = new Tips(view, () => this.keys !== 'none')
    this.commands = this.command()
    new Surface(view.surface, view.stage, this.gestures())
    this.listen()
    this.watch()
    this.restore()
    this.configure()
    if (media.items.length) this.began()
  }

  /** Take over the attributes that can change at any time. */
  configure() {
    const { element, view } = this
    const language = element.closest('[lang]')?.getAttribute('lang') || navigator.language
    this.words = new Words(language, element.labels)
    this.keys = element.getAttribute('keys') ?? 'inside'
    this.bare = element.hasAttribute('nocontrols')
    view.stage.classList.toggle('bare', this.bare)
    translate(view, this.words)
    this.named = ''
    this.refresh()
  }

  /** Whether a picture stands in until the video has one. */
  private get posed() {
    return Boolean(this.poster) || this.view.posters.assignedElements().length > 0
  }
  /** The lines of the picture that the player has room for. */
  get pixels() {
    return Math.min(this.height, (this.width * 9) / 16) * devicePixelRatio
  }

  /** Open the title if it is time for that: at once, when it comes near, or by a press. */
  plan() {
    const { media, element } = this
    if (media.stage !== 'cold' || !this.near) return
    if (element.hasAttribute('autoplay') && !media.started) return void this.start()
    const { connection } = navigator as Navigator & { connection?: { saveData?: boolean } }
    const preload = element.getAttribute('preload') ?? (connection?.saveData ? 'none' : 'metadata')
    if (preload === 'auto' || (preload !== 'none' && !this.posed)) media.open()
  }
  /** Play because the page says so. Where the browser does not let sound start yet, the
   * picture starts without it, and a button brings it back. */
  start() {
    if (!this.engine.audible && !this.level.muted) {
      this.silenced = true
      this.level.mute()
      this.applyLevel()
    }
    return this.media.play()
  }

  /** The SDK is there. */
  private connect(player: XvpPlayer) {
    const { media, level, element } = this
    const { signal } = this.life
    this.applyLevel()
    this.subtitles.style()
    for (const type of FORWARDED)
      player.on(type, (detail) => element.dispatchEvent(new CustomEvent(type, { detail })))
    // The page can also change these on the player itself.
    player.on('volumechange', ({ volume, muted }) => {
      level.follow(volume, muted)
      this.refresh()
    })
    player.on('ratechange', ({ playbackRate }) => {
      if (!this.hurried) this.settings.speed = playbackRate
    })
    player.subscribe((now) => media.observe(now), { signal, interval: 250 })
  }

  /** Opening can finish between two snapshots. A song waits for a press even then. */
  changed() {
    if (this.silenced && this.media.audioOnly) {
      this.silenced = false
      this.media.pause(new DOMException('A song waits for a press.', 'NotAllowedError'))
      this.sound(() => this.level.mute())
    } else this.render()
  }

  /** Another title has its turn. */
  began() {
    this.warning = ''
    this.settings.reset()
    this.song.reset()
    this.furnish()
  }
  /** What comes with the title, and can arrive or change after it. */
  furnish() {
    const { media, view } = this
    const { item } = media
    this.subtitles.offer(item?.subtitles ?? [])
    const { chapters } = item ?? {}
    this.chapters = chapters && !address(chapters) ? chapters : undefined
    this.gathered = -1
    URL.revokeObjectURL(this.poster)
    const art = item?.poster
    this.poster = !art ? '' : address(art) ? String(art) : URL.createObjectURL(art)
    hide(view.picture, !this.poster)
    if (this.poster) view.picture.src = this.poster
    else view.picture.removeAttribute('src')
    if (media.ready) this.subtitles.begin()
    this.mark()
    this.refresh()
  }
  /** Put the chapters and the pictures on the timeline. A title that waits for its first press
   * has neither yet. */
  private mark() {
    const { item, ready } = this.media
    this.timeline.reset(this.offered, ready ? item?.thumbnails?.toString() : undefined)
  }
  /** The title is open. */
  private begin() {
    this.warning = this.media.now!.message
    this.settings.begin()
    this.subtitles.begin()
    this.mark()
    hide(this.view.held, true)
    void this.song.read()
  }
  /** The chapters of the page, or else those of the video. */
  private get offered() {
    const { player, ready } = this.media
    return this.chapters ?? (ready ? player!.chapters : [])
  }
  /** Read a file of chapters. It loads beside the title, and can come later. */
  private async readChapters() {
    const { item, turn } = this.media
    const { chapters } = item ?? {}
    if (!address(chapters)) return
    try {
      const answer = await fetch(chapters, { signal: this.life.signal })
      const cues = answer.ok ? readCues(await answer.text()) : []
      if (turn !== this.media.turn || item !== this.media.item || !cues.length) return
      this.chapters = cues.map(({ start, text }) => ({ start, title: text }))
      this.mark()
      this.refresh()
    } catch {
      // The video plays without them.
    }
  }
  /** Keep the picture on the screen while the same title opens in another size. */
  async hold() {
    const { media, view } = this
    if (!media.ready || media.audioOnly) return
    try {
      const size = Math.min(2048, Math.round(view.stage.clientWidth * devicePixelRatio))
      const image = await createImageBitmap(await media.player!.snapshot(size))
      view.held.width = image.width
      view.held.height = image.height
      view.held.getContext('2d')!.drawImage(image, 0, 0)
      image.close()
      hide(view.held, false)
      this.refresh()
    } catch {
      // A protected picture cannot be copied.
    }
  }

  private listen() {
    const { view, media, level, element } = this
    const { signal } = this.life
    const on = (button: HTMLElement, act: () => void) => button.addEventListener('click', act)
    on(view.start, () => media.play())
    on(view.play, () => media.toggle())
    on(view.retry, () => {
      if (element.dispatchEvent(new CustomEvent('retry', { cancelable: true }))) media.retry()
    })
    on(view.previous, () => this.turn(-1))
    on(view.next, () => this.turn(1))
    on(view.back, () => this.skip(-10))
    on(view.forward, () => this.skip(10))
    on(view.mute, () => this.sound(() => level.mute()))
    on(view.unmute, () => this.sound(() => level.mute()))
    view.volume.addEventListener('input', () =>
      this.sound(() => level.set(view.volume.valueAsNumber)),
    )
    on(view.time, () => {
      this.countdown = !this.countdown
      this.refresh()
    })
    on(view.live, () => {
      media.goLive()
      media.play()
    })
    on(view.skip, () => media.player?.navigation.skipMarker())
    on(view.pip, () => void this.float())
    on(view.restore, () => {
      view.stage.focus({ preventScroll: true })
      void this.float(false)
    })
    on(view.full, () => void this.full.toggle())
    on(view.cc, () => {
      if (this.menu.dismissed) return
      const title = this.words.say('subtitles')
      // One language needs no list.
      if (this.subtitles.list.length < 2) void this.subtitles.toggle()
      else this.menu.show(() => ({ title, rows: this.subtitles.rows() }), view.cc)
    })
    // After a click the keys control the player again, and not the button.
    view.stage.addEventListener('click', (event) => {
      const { target, detail } = event
      if (!(target instanceof Element) || !detail || this.menu.open) return
      if (view.menu.contains(target) || view.shortcuts.contains(target)) return
      view.stage.focus({ preventScroll: true })
    })
    view.controls.addEventListener('pointerdown', () => this.idle.show())
    view.posters.addEventListener('slotchange', () => this.refresh())
    view.bump.addEventListener('animationend', () => this.settle())

    // The engine loads while the viewer reaches for the button.
    const reach = () => {
      if (media.stage === 'cold') this.engine.load().catch(() => {})
    }
    for (const type of ['pointerenter', 'touchstart', 'focusin'])
      element.addEventListener(type, reach, { signal, passive: true })

    const key = (event: KeyboardEvent) => this.key(event)
    element.addEventListener('keydown', key, { signal })
    addEventListener('keydown', key, { signal })
  }

  /** Follow the size of the player, its place on the page, and the page itself. */
  private watch() {
    const { view, element, touch } = this
    const { signal } = this.life
    const size = new ResizeObserver(([entry]) => {
      const { width, height } = entry!.contentRect
      Object.assign(this, { width, height })
      this.arrange()
      this.placeCaptions()
      squeeze(view)
      clearTimeout(this.growing)
      this.growing = window.setTimeout(() => this.media.grow(), 500)
    })
    size.observe(view.stage)
    const near = new IntersectionObserver(
      (entries) => {
        if (!entries.some((entry) => entry.isIntersecting)) return
        near.disconnect()
        this.near = true
        this.plan()
      },
      { rootMargin: '300px' },
    )
    near.observe(element)
    const seen = new IntersectionObserver(
      (entries) => (this.visible = entries.at(-1)!.intersectionRatio >= 0.75),
      { threshold: [0, 0.75] },
    )
    seen.observe(element)
    signal.addEventListener('abort', () => {
      for (const observer of [size, near, seen]) observer.disconnect()
    })
    this.arrange()
    touch.addEventListener('change', () => this.arrange(), { signal })
    // Safari puts a button of its own over an iPad's fullscreen.
    const { vendor, maxTouchPoints } = navigator
    view.stage.classList.toggle('ipad', vendor.startsWith('Apple') && maxTouchPoints > 1)
    document.addEventListener('visibilitychange', () => this.hidden(), { signal })
    // The browser can keep the page, and show it again much later.
    addEventListener('pagehide', () => this.media.pause(), { signal })
  }

  /** Place the controls for a mouse or for a thumb. A player of one line has no room for the
   * large buttons of the second. */
  private arrange() {
    const thumb = this.touch.matches && !(this.height && this.height < 130)
    if (thumb === this.thumb) return
    this.thumb = thumb
    arrange(this.view, thumb)
    this.refresh()
  }

  /** A wide picture in a tall player leaves room below. Subtitles belong there, near the
   * picture and not over it. */
  private placeCaptions() {
    const { width = 0, height = 0 } = this.media.now ?? {}
    const below = width ? (this.height - (this.width * height) / width) / 2 : 0
    const { classList, style } = this.view.stage
    classList.toggle('tall', below > TALL)
    style.setProperty('--below', below > TALL ? below + 'px' : '')
  }

  /** A hidden page is still heard on a computer. Phones pause a video, but not a song, and
   * nobody misses a silent one. */
  private hidden() {
    const { media, level, touch } = this
    if (!document.hidden) {
      if (this.waiting) media.play()
      this.waiting = false
      return
    }
    if (!media.wanted || media.audioOnly || media.now?.pictureInPicture) return
    if (!touch.matches && !level.muted) return
    this.waiting = level.muted
    media.pause()
  }

  private key(event: KeyboardEvent) {
    const { view, element, keys } = this
    const inside = event.composedPath().includes(element)
    // The listener of the window hears every key a second time.
    if (inside === (event.currentTarget === window)) return
    if (keys === 'none' || (!inside && keys !== 'page') || this.bare) return
    if (view.shortcuts.open || this.media.stage === 'empty') return
    if (!inside && (event.target as Element).closest?.('dialog, [role="dialog"]')) return
    const [target] = event.composedPath()
    const slider = target === view.seek ? 'seek' : target === view.volume ? 'volume' : undefined
    press(event, this.commands, slider)
  }

  private command(): Commands {
    const { media, level, view } = this
    return {
      toggle: () => this.toggle(),
      skip: (seconds) => this.skip(seconds),
      jump: (tenth) => {
        const { range, live } = media
        if (!range || live) return
        media.seek((range.end * tenth) / 10)
        this.idle.show()
      },
      frame: (direction) => {
        if (!media.ready || media.audioOnly || media.now!.reader) return
        media.pause()
        media.player!.stepFrame(direction)
      },
      louder: (by) => {
        if (denied(view.mute)) return
        this.sound(() => level.set(level.value + by))
        this.bumpLevel()
      },
      mute: () => {
        if (denied(view.mute)) return
        this.sound(() => level.mute())
        this.bumpLevel()
      },
      faster: (steps) => {
        this.settings.faster(steps)
        this.bump(this.words.speed(this.settings.speed), 'speed')
      },
      captions: () => void this.captions(),
      pip: () => {
        if (!view.pip.hidden && !denied(view.pip)) void this.float()
      },
      fullscreen: () => {
        if (this.full.available && !denied(view.full)) void this.full.toggle()
      },
      escape: () => {
        // An open menu closes first, and the browser does that.
        if (!this.full.filled || this.menu.open) return false
        void this.full.leave()
        return true
      },
      title: (direction) => this.turn(direction),
      shortcuts: () => explain(view, this.words),
    }
  }

  private gestures(): Gestures {
    const { media } = this
    const fresh = () => !media.started
    return {
      toggle: () => this.toggle(),
      fullscreen: () => this.commands.fullscreen(),
      controls: () => {
        if (fresh()) media.play()
        else if (this.idle.shown && media.wanted) this.idle.hide()
        else this.idle.show(3200)
      },
      skip: (side) => {
        if (fresh()) media.play()
        else this.skip(side === 'back' ? -10 : 10, true)
      },
      hurry: (on) => this.hurry(on),
      whole: () => this.full.on,
      spread: (on) => {
        this.settings.spread(on)
        this.bump(this.words.say(on ? 'cover' : 'contain'), 'fit')
      },
      dismissed: () => this.menu.dismissed,
    }
  }

  private toggle() {
    const { media } = this
    if (media.stage === 'empty') return
    media.toggle()
    // For a thumb, the large button in the middle already says it.
    if (media.ready && !this.thumb) this.bump('', media.wanted ? 'play' : 'pause', 'middle')
  }
  private turn(direction: -1 | 1) {
    const { media } = this
    if (direction > 0 ? media.hasNext : media.hasPrevious) media.goTo(media.index + direction)
  }
  /** Move by some seconds. Presses in a row add up. */
  private skip(seconds: number, quiet = false) {
    const { media } = this
    if (!media.range || media.stage === 'failed') return
    const side = seconds < 0 ? 'back' : 'forward'
    const now = performance.now()
    const before = this.skipped.side === side && now < this.skipped.until ? this.skipped.total : 0
    const total = before + Math.abs(seconds)
    this.skipped = { side, until: now + 900, total }
    media.seek(media.position + seconds)
    this.bump(this.words.say('seconds', { count: total }), side, side)
    if (!quiet) this.idle.show()
  }
  private hurry(on: boolean) {
    const { media, view, settings } = this
    if (on && (!media.wanted || !media.ready || media.live || this.bare)) return false
    this.hurried = true
    media.player!.playbackRate = on ? 2 : settings.speed
    this.hurried = on
    if (on) {
      this.bump(this.words.speed(2), 'speed')
      view.bump.classList.replace('shown', 'held')
      this.idle.hide()
    } else this.settle()
    return on
  }
  private async float(open = !this.media.now?.pictureInPicture) {
    const { player } = this.media
    try {
      await player!.setPictureInPicture(open)
    } catch {
      this.tell(this.words.transport.pipUnavailable)
    }
  }
  private async captions() {
    if (!this.media.ready || !this.subtitles.list.length || denied(this.view.cc)) return
    await this.subtitles.toggle()
    this.bump(this.words.say('subtitles') + ': ' + this.subtitles.label, 'captions')
  }
  private async save() {
    const { player, position } = this.media
    try {
      const picture = URL.createObjectURL(await player!.snapshot())
      const name = [this.title || 'video', clock(position).replaceAll(':', '.')].join(' ')
      h('a', { href: picture, download: name + '.png' }).click()
      setTimeout(() => URL.revokeObjectURL(picture), 10_000)
    } catch {
      this.tell(this.words.transport.snapshotFailed)
    }
  }

  /** Change the volume as the viewer asks. */
  private sound(change: () => void) {
    change()
    this.silenced = false
    this.applyLevel()
    this.remember()
    this.refresh()
  }
  /** Hand the volume to the player. */
  applyLevel() {
    const { player } = this.engine
    const { heard, muted } = this.level
    if (player) Object.assign(player, { volume: heard, muted })
    else this.refresh()
  }
  private restore() {
    if (!this.element.hasAttribute('remember')) return
    const { volume, muted, look, language } = recall<Memory>(MEMORY)
    if (volume && !this.element.hasAttribute('muted')) this.level.follow(volume, Boolean(muted))
    if (look) this.subtitles.restore(look)
    if (language === null || (typeof language === 'string' && language.length <= 128))
      this.subtitles.wish = language
  }
  private remember() {
    if (!this.element.hasAttribute('remember') || this.silenced) return
    const { heard: volume, muted } = this.level
    const { look, wish: language } = this.subtitles
    keep(MEMORY, { volume, muted, look, language } satisfies Memory)
  }

  /** Answer a key or a gesture on the picture itself. */
  private bump(text: string, symbol?: IconName, side?: Side) {
    const { bump } = this.view
    bump.ariaHidden = 'true'
    bump.className = ''
    bump.dataset.side = side ?? ''
    bump.replaceChildren(...(symbol ? [icon(symbol)] : []), text)
    // Start the animation again.
    void bump.offsetWidth
    bump.className = 'shown'
  }
  private bumpLevel() {
    const { value } = this.level
    this.bump(this.words.percent(value), value ? 'volume' : 'muted')
  }
  /** Say something that the viewer did not ask for, to everyone. */
  tell(message: string) {
    const { bump } = this.view
    this.bump(message)
    bump.ariaHidden = 'false'
    bump.className = 'shown message'
  }
  /** Another title or size plays instead of the one that does not. */
  skippedTitle(name: string) {
    this.tell(this.words.say('skipped', { name }))
  }
  /** Tell the page about a title that does not play. Viewers read less about it. */
  failed(detail: Error) {
    console.warn('XVP:', detail.message)
    this.refresh()
    this.element.dispatchEvent(new CustomEvent('error', { detail }))
  }
  private settle() {
    const { bump } = this.view
    bump.className = ''
    bump.replaceChildren()
  }

  /** Whether the controls have to stay. */
  private get busy() {
    const { media, view } = this
    // A song has no picture that the controls could cover.
    if (!media.wanted || media.audioOnly || this.menu.open || this.timeline.busy) return true
    if (view.shortcuts.open) return true
    if (view.controls.querySelector(':focus-visible')) return true
    // A finger leaves its last button in the hover state.
    return !this.touch.matches && view.controls.matches(':hover')
  }

  /** Show everything again, whatever the last update knew. */
  refresh() {
    this.drawn = ''
    this.due = 0
    this.timeline.refresh()
    this.render()
  }

  /** Follow the player. This only touches what has changed. */
  private render() {
    const { media } = this
    if (this.life.signal.aborted) return
    if (media.stage === 'opening' && this.gathered !== media.turn) {
      this.gathered = media.turn
      void this.readChapters()
    }
    if (media.ready && media.asked !== this.known) {
      this.known = media.asked
      this.begin()
    }
    // A browser can drop the focus as soon as it measures something below.
    const { activeElement } = this.view.stage.getRootNode() as ShadowRoot
    const now = performance.now()
    if (now >= this.due) {
      this.due = now + 250
      this.renderSlowly(now)
    } else {
      // A paused player may have nothing to report after this.
      this.later ??= window.setTimeout(() => {
        this.later = undefined
        this.render()
      }, this.due - now)
    }
    this.renderState()
    if (activeElement) this.keepFocus(activeElement)
    this.follow(now)
    this.announce()
  }
  /** The focus moves on from a button that goes away. The menu does that for its own rows. */
  private keepFocus(from: Element) {
    const { stage, menu, play } = this.view
    if (menu.contains(from) || (from.getClientRects().length && !from.matches(':disabled'))) return
    const root = stage.getRootNode() as ShadowRoot
    // The page can have moved it meanwhile.
    if (root.activeElement !== from && document.activeElement !== document.body) return
    play.focus({ preventScroll: true })
    // The controls can be away, too.
    if (root.activeElement !== play) stage.focus({ preventScroll: true })
  }
  /** Move what follows each picture, while the controls show. */
  private readonly follow = (now: number) => {
    cancelAnimationFrame(this.frame)
    this.song.tick(now)
    if (!this.idle.shown) return
    this.timeline.update()
    this.renderTime()
    if (this.media.state === 'playing') this.frame = requestAnimationFrame(this.follow)
  }
  /** Tell the page what the player does. A listener can already act on it. */
  private announce() {
    const { state, wanted, ready } = this.media
    const waits = ['loading', 'buffering', 'reconnecting'].includes(state)
    const flow = !wanted ? '' : waits ? 'waiting' : state === 'playing' ? state : ''
    const { element, told: previous, willing, opened, flowing } = this
    Object.assign(this, { told: state, willing: wanted, opened: ready, flowing: flow })
    const say = (type: string) => element.dispatchEvent(new Event(type))
    if (state !== previous)
      element.dispatchEvent(new CustomEvent('statechange', { detail: { state, previous } }))
    // The names of a video element, for controls that know only those.
    if (ready && !opened) say('loadedmetadata')
    if (wanted !== willing) say(wanted ? 'play' : 'pause')
    if (flow && flow !== flowing) say(flow)
  }

  private renderTime() {
    const { view, media, timeline, countdown } = this
    const { position } = timeline
    const { duration, live } = media
    const left = countdown && !live
    write(
      view.current,
      left
        ? '−' + clock(Math.ceil(duration - position))
        : live
          ? timeline.time(position)
          : clock(position),
    )
    const time = live
      ? view.current.textContent
      : view.current.textContent + ' / ' + view.duration.textContent + ', ' + view.time.dataset.tip
    if (view.time.ariaLabel !== time) view.time.ariaLabel = time
    write(view.chapter, live ? '' : (timeline.chapterAt(position)?.title ?? ''))
  }

  /** What changes now and then, or costs something to ask for. */
  private renderSlowly(now: number) {
    const { view, media, subtitles } = this
    const { ready, live } = media
    const { transport } = this.words
    this.count = media.titles.length
    const { list, on } = subtitles
    hide(view.cc, !list.length)
    view.cc.classList.toggle('on', on)
    view.cc.ariaPressed = String(on)
    const menu = list.length > 1
    view.cc.ariaHasPopup = menu ? 'menu' : null
    face(view.cc, 'captions', this.words.say('subtitles'))
    view.cc.dataset.tip = this.words.say(menu ? 'subtitles' : on ? 'subtitlesOff' : 'subtitlesOn')

    const { activeMarker } = (ready && media.now) || {}
    hide(view.skip, !activeMarker)
    if (activeMarker)
      write(view.skip, this.words.say(activeMarker.kind === 'intro' ? 'skipIntro' : 'skipCredits'))

    const { late } = media
    hide(view.live, !live)
    view.live.classList.toggle('now', !late)
    view.live.disabled = !late
    view.live.dataset.tip = transport.goLive
    hide(view.time, live ? !late : !media.duration)
    const loaded = (ready && media.player!.buffered.at(-1)?.end) || 0
    if (loaded !== this.loaded) this.element.dispatchEvent(new Event('progress'))
    this.loaded = loaded
    if (this.idle.shown) this.timeline.updateSlowly(now)
    this.renderTitle()
    this.statistics.update(now)
  }

  private get title() {
    const { item, items, titles, index } = this.media
    // Only a list has names of its own for its channels.
    const channel = items.length === 1 ? titles[index] : undefined
    return item?.title || this.song.title || nameOf(item) || channel || ''
  }
  private renderTitle() {
    const { view, media, song } = this
    const { audioOnly, turn, index, item } = media
    // A station says what it plays, and then its own name is that of the artist.
    const station = song.station()
    const title = station || this.title
    const artist = station ? this.title : item?.artist || song.artist
    const album = station ? '' : song.album
    write(view.heading, audioOnly ? '' : [this.title, station].filter(Boolean).join(' · '))
    write(view.song.title, title || this.words.transport.audioOnly)
    write(view.song.artist, [artist, album].filter(Boolean).join(' · '))
    view.stage.classList.toggle('headed', Boolean(title) && !audioOnly)
    this.introduce(title, artist, album)
    const named = [turn, title, artist, album].join('\n')
    if (named === this.named) return
    this.named = named
    this.label(this.title || this.words.transport.player)
    if (media.stage === 'empty') return
    const detail = { index, count: Math.max(this.count, 1), title, artist, album }
    this.element.dispatchEvent(new CustomEvent('titlechange', { detail }))
  }
  /** Tell the system what plays, for the controls that it has itself. */
  private introduce(title: string, artist: string, album: string) {
    const { media, bare } = this
    if (bare || !media.ready || !media.started) return
    const { cover } = this.view.song
    const art = (media.audioOnly && cover.src) || this.poster
    const introduced = [media.asked, title, artist, album, art].join('\n')
    if (introduced === this.introduced) return
    this.introduced = introduced
    media.player!.setMediaSession({
      title: title || document.title,
      artist,
      album,
      artwork: art ? [{ src: new URL(art, document.baseURI).href }] : [],
    })
  }

  private renderState() {
    const { media, view, level, count } = this
    const { stage, state, wanted, ready, live, audioOnly, duration, started, turn } = media
    const floating = ready && media.now!.pictureInPicture
    const filled = this.full.on
    const drawn = [
      [stage, state, wanted, ready, live, audioOnly, duration, started, turn, count, floating],
      [filled, level.value, this.silenced, media.failure?.message, Boolean(media.range)],
      [media.now?.width, media.now?.height],
    ].join()
    if (drawn === this.drawn) return
    this.drawn = drawn
    const { transport } = this.words
    const ended = state === 'ended'
    if (ready && started) this.revealed = turn

    const { classList } = view.stage
    for (const [name, on] of Object.entries({
      cold: stage === 'cold' || stage === 'empty',
      fresh: !started,
      song: audioOnly,
      live,
      whole: filled,
      posed: !audioOnly && (!view.held.hidden || (this.posed && this.revealed !== turn)),
    }))
      classList.toggle(name, on)

    // The large button waits for the first press, and for the one after the end.
    const resting = !wanted && !floating && !audioOnly && stage !== 'empty' && stage !== 'failed'
    const action = wanted ? 'pause' : ended ? 'replay' : 'play'
    hide(view.start, !resting || (started && (this.thumb || !ended)))
    face(
      view.start,
      ended ? 'replay' : 'play',
      transport.surface(ended ? 'replay' : 'play', audioOnly),
    )
    face(view.play, action, transport[action])
    view.play.disabled = stage === 'empty'

    hide(view.previous, count < 2)
    hide(view.next, count < 2)
    view.previous.disabled = !media.hasPrevious
    view.next.disabled = !media.hasNext
    const fixed = !media.range
    view.back.disabled = view.forward.disabled = fixed || stage === 'failed'
    // A camera has no other place to go to.
    for (const control of [view.back, view.forward, view.timeline]) hide(control, live && fixed)
    view.time.disabled = live
    write(view.duration, clock(duration))
    view.time.dataset.tip = this.words.say(this.countdown ? 'elapsed' : 'remaining')

    const { value } = level
    face(view.mute, value ? 'volume' : 'muted', value ? transport.mute : transport.unmute)
    view.volume.valueAsNumber = value
    view.volume.style.setProperty('--amount', value * 100 + '%')
    view.volume.setAttribute('aria-valuetext', this.words.percent(value))
    hide(view.unmute, !this.silenced || !started || stage === 'failed')
    view.stage.style.setProperty('--unmute', view.unmute.offsetWidth + 'px')

    hide(view.pip, !ready || (!floating && !media.player!.canPictureInPicture))
    face(view.pip, 'pip', floating ? transport.exitPip : transport.enterPip)
    hide(view.away, !floating)
    hide(view.full, !this.full.available)
    face(
      view.full,
      filled ? 'small' : 'full',
      filled ? transport.exitFullscreen : transport.enterFullscreen,
    )
    this.renderNotice()
    if (ready && started) this.warn()
    this.placeCaptions()
    if (ready) this.song.show(audioOnly)
    else if (stage !== 'opening') this.song.show(false)
    squeeze(view)

    if (wanted && !level.muted) {
      if (loudest !== media) loudest?.pause()
      loudest = media
    }
    // Starting, stopping and the end bring the controls back. A short stall does not.
    const moved = [stage, wanted, ended, turn].join()
    if (moved !== this.moved) this.idle.show()
    this.moved = moved
  }

  /** What the player waits for, or why it stopped. */
  private renderNotice() {
    const { view, media } = this
    const { state, wanted, ready, failure } = media
    const { transport } = this.words
    const reasons: Partial<Record<typeof state, string>> = {
      loading: transport.loading,
      buffering: transport.buffering,
      reconnecting: transport.reconnecting,
    }
    const reason = wanted || ready ? reasons[state] : undefined
    const kind = failure ? 'error' : reason ? 'wait' : ''
    if (view.notice.dataset.kind !== kind) view.notice.dataset.kind = kind
    clearTimeout(this.explaining)
    if (failure) write(view.status, this.explain(failure))
    else if (!reason) write(view.status, '')
    // A wait needs words only when it lasts.
    else if (view.status.textContent) write(view.status, reason)
    else this.explaining = window.setTimeout(() => write(view.status, reason), 2500)
  }
  /** Say once that the title plays without its sound. */
  private warn() {
    if (!this.warning) return
    this.warning = ''
    this.tell(this.words.say('soundless'))
  }
  /** An error of the SDK in plain words, or what the page itself says. */
  private explain({ code = '', message }: Error & { code?: string }) {
    if (!this.engine.player) return this.words.say('noStart')
    const known = ['network', 'http', 'timeout', 'unsupported', 'media', 'drm']
    return known.includes(code) ? this.words.say(code as InterfaceWord) : message
  }

  /** Release everything. The element makes a new one when it returns to a page. */
  destroy() {
    if (loudest === this.media) loudest = undefined
    clearTimeout(this.explaining)
    clearTimeout(this.later)
    clearTimeout(this.growing)
    cancelAnimationFrame(this.frame)
    this.timeline.reset([])
    this.idle.close()
    this.tips.hide()
    this.menu.destroy()
    this.full.close()
    this.life.abort()
    this.song.close()
    this.subtitles.offer([])
    this.engine.close()
    URL.revokeObjectURL(this.poster)
  }
}

/** Whether the page has taken a button away with its styles. Then its key does nothing either. */
function denied(button: HTMLElement) {
  if (button.hidden || button.classList.contains('crowded')) return false
  return getComputedStyle(button).display === 'none'
}
