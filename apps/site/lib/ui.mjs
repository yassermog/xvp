// Small pieces of markup that several pages share.
import { sponsors } from '../data/people.mjs'

export const escape = (text) =>
  String(text)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')

export const sponsorList = `<ul class="people logos">${sponsors
  .map(
    ({ name, url, image }) =>
      `<li><a href="${url}" rel="sponsored noopener"><img draggable="false" src="${image}" width="96" height="96" alt="">${escape(name)}</a></li>`,
  )
  .join('')}</ul>`

export const write = (subject) =>
  `mailto:hello@xvpfoundation.com?subject=${encodeURIComponent(subject)}`
export const sponsorButton =
  '<a class="button quiet" href="https://github.com/sponsors/xvpfoundation">Become a sponsor</a>'

// Fine print behind a small i. The browser opens and closes it, so it works
// without scripts. Each note on a page needs its own id and says what it is about.
export const note = (id, about, text) =>
  `<button type="button" class="note-mark" popovertarget="note-${id}" aria-label="${escape(about)}"></button><span class="note-card" id="note-${id}" popover>${text}</span>`

/** Where the player of a platform is. The web player is a site of its own, so it gets a tab. */
export const link = ({ url }) =>
  `href="${url}"${url === 'https://xvp.app/' ? ' target="_blank" rel="noopener"' : ''}`

/** The button for a player. */
export const getButton = ({ label, ...player }) => `<a class="button" ${link(player)}>${label}</a>`

export const more = (summary, body, { wide = false, id = '' } = {}) =>
  `<details class="more"${id ? ` id="${id}"` : ''}><summary>${summary}</summary><div class="more-body${wide ? ' wide' : ''}">${body}</div></details>`

/** The text of the page, for whoever gives it to a coding agent. The build writes the file. */
export const asMarkdown =
  '<div class="actions as-markdown"><button type="button" class="button quiet small copy-page" hidden>Copy as Markdown</button><a class="go" href="index.md">View as Markdown</a></div>'

export const list = (items) => new Intl.ListFormat('en').format(items)
export const number = (value) => value.toLocaleString('en-US')

/** Bars from zero, smallest value first. Every bar carries its own name and value.
    A bar that stands for a time fills in exactly that time. */
export const bars = (rows) => {
  const most = Math.max(...rows.map(({ value }) => value))
  return `<ol class="bars">${rows
    .toSorted((a, b) => a.value - b.value)
    .map(
      ({ name, value, text, ours }) =>
        `<li${ours ? ' class="ours"' : ''} style="--share:${(value / most).toFixed(4)}${/\d\s?m?s$/.test(text) ? `;--time:${Math.round(value)}ms` : ''}"><span class="name">${name}</span><span class="value">${text}</span><span class="bar" aria-hidden="true"><i></i></span></li>`,
    )
    .join('')}</ol>`
}

/** Goes right after an element with `data-chart` whose bars show times. */
export const raceKey =
  '<p class="key race-key" hidden>The bars fill in real time. <button type="button">Run it again</button></p>'
