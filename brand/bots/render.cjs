// Node 24, sharp 0.35.6
const sharp = require('sharp')
const fs = require('node:fs')
process.chdir(__dirname)
const {
  head,
  n: ink,
  c: cream,
  p,
  el,
  group,
  deg,
} = require('../boki/source/rig.cjs')
const cast = [
  ['boki', '#ffaa0b'],
  ['sprout', '#ffcb73', '#dc7a29'],
  ['luna', '#798bac', '#35435d'],
  ['momo', '#fffaf2', '#30334a'],
  ['tide', '#c97136', '#693626'],
  ['pico', '#343750', '#efa053'],
]
function pup([id, coat, accent], hop, tilt, blink, look, ask, ping) {
  const left = hop * 10,
    right = hop * 6
  if (id === 'boki')
    return head({
      x: 64,
      y: 52,
      w: 115,
      angle: tilt,
      ear: -left,
      earR: -right,
      blink,
      lookX: look / 115,
      lookY: ping ? -0.027 : 0,
      brow: ask ? 9 : hop * 6,
    })
  const mirror = (s) =>
    s + '<g transform="translate(128 0) scale(-1 1)">' + s + '</g>'
  const fill = (d, color) => p(d, color, 'none')
  const edge = (d, color) => p(d, color, ink, 4)
  const fluffy = id === 'luna' || id === 'pico'
  const ear = fluffy
    ? edge('M15 64 Q10 40 21 12 Q25 3 36 12 L58 36Z', coat) +
      fill('M22 48 Q21 35 26 19 Q35 24 43 37Z', '#ffae9e')
    : edge('M43 35 Q30 19 14 43 C2 63 1 98 17 98 Q35 99 39 68 Z', accent) +
      fill('M11 76 Q13 44 29 40 Q18 49 11 76', '#ffffff55')
  const ears = mirror(group('ear', deg(fluffy ? left : -left, 31, 45), ear))
  const outline = fluffy
    ? 'M64 27 Q100 27 109 63 L116 74 L111 75 Q121 89 109 98 Q96 114 64 115 Q32 114 19 98 Q7 89 17 75 L12 74 L19 63 Q28 27 64 27Z'
    : 'M64 24 C96 24 103 43 105 63 C118 100 96 115 64 115 C32 115 10 100 23 63 Q26 24 64 24Z'
  const bib = 'M10 85 Q25 76 45 81 Q64 64 83 81 Q103 76 118 85 V119 H10Z'
  const marks = {
    sprout:
      el(64, 91, 31, 22, '#ffeac2') +
      fill('M41 34 Q51 20 70 24 L60 34 L64 27Z', '#fff1af'),
    luna:
      mirror(
        fill('M64 77 Q49 23 27 53 Q19 66 9 63 L11 111 L64 120Z', cream) +
          fill('M35 43 Q42 36 51 42 Q43 47 35 43', cream),
      ) + fill(bib, cream),
    momo:
      el(42, 62, 20, 23, accent) +
      el(83, 34, 10, 9, accent) +
      el(100, 83, 5, 6, accent) +
      el(91, 91, 3, 3, accent) +
      el(29, 91, 5, 4, accent),
    tide:
      fill('M51 21 Q66 58 46 80 L82 80 Q62 59 78 21Z', cream) +
      fill(bib, cream) +
      mirror(el(42, 49, 8, 4, '#ffcb73')),
    pico:
      fill(bib, cream) +
      mirror(el(42, 49, 8, 5, accent) + el(32, 80, 11, 6, accent)) +
      el(64, 87, 22, 14, cream),
  }[id]
  const face =
    fill(outline, coat) +
    '<clipPath id="mask">' +
    fill(outline, 'white') +
    '</clipPath><g clip-path="url(#mask)">' +
    marks +
    '</g>' +
    edge(outline, 'none')
  const eye = (x, light) => {
    const y = 66 - (ping ? 3 : 0)
    if (blink > 0.75)
      return p(
        'M' + (x - 6) + ' ' + y + 'q6 -5 12 0',
        'none',
        light ? cream : ink,
        3.8,
      )
    return (
      (light ? el(x, y, 8, 10 * (1 - blink), cream) : '') +
      el(x, y, 6, 8.5 * (1 - blink), ink) +
      el(x - 1.8, y - 3, 2, 2, 'white')
    )
  }
  const eyes = group(
    'eyes',
    'translate(' + look + ' 0)',
    eye(43, id === 'momo' || id === 'pico') + eye(85, id === 'pico'),
  )
  const mouth = group(
    'snout',
    'translate(' + look * 0.6 + ' ' + (ping ? -2 : 0) + ')',
    (!ask
      ? p(
          'M55 94 Q54 ' +
            (121 + hop * 6) +
            ' 70 ' +
            (107 + hop * 3) +
            ' Q75 104 73 94Z',
          '#ff7481',
          ink,
          3,
        )
      : '') +
      p(
        'M64 86V90 C64 99 48 100 46 91 M64 90 C64 99 80 100 82 91',
        cream,
        ink,
        3.6,
      ) +
      fill('M53 79 C53 72 75 72 75 79 Q74 86 64 89 Q54 86 53 79', ink) +
      el(60, 78, 3, 1.5, '#ffffff75'),
  )
  return group('pup', deg(tilt, 64, 68), ears + face + eyes + mouth)
}
function draw(bot, state, t, still = false) {
  const ping = state === 'unread',
    ask = state === 'waiting'
  const bump = (at, width) =>
    Math.abs(t - at) < width
      ? (1 + Math.cos((Math.PI * (t - at)) / width)) / 2
      : 0
  const hop = still
    ? 0
    : ping
      ? bump(0.34, 0.23) + 0.42 * bump(0.76, 0.19)
      : ask
        ? bump(0.41, 0.27)
        : 0
  const tilt = ask
    ? still
      ? 8
      : 7 + 7 * bump(0.49, 0.33) - 12 * bump(1.05, 0.31)
    : 0
  const blink = still ? 0 : Math.max(bump(0.1, 0.09), bump(1.26, 0.1))
  const path = (d, fill, w = 4) =>
    `<path d="${d}" fill="${fill}" stroke="${ink}" stroke-width="${w}"/>`
  const oval = (x, y, rx, ry, c, w = 0) =>
    `<ellipse cx="${x}" cy="${y}" rx="${rx}" ry="${ry}" fill="${c}" stroke="${ink}" stroke-width="${w}"/>`
  const badge =
    state === 'quiet'
      ? ''
      : `<g transform="translate(103 27) scale(${1 + 0.06 * hop})">` +
        (ping
          ? path(
              'M0 -21 Q3 -4 19 0 Q3 4 0 21 Q-4 4 -19 0 Q-4 -4 0 -21Z',
              '#ffeb68',
              4,
            )
          : oval(0, 0, 18, 18, '#ff4858', 4) +
            '<path d="M0 -9V2 M0 9v.2" stroke="white" stroke-width="6"/>') +
        '</g>'
  return `<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 128 128" stroke-linecap="round" stroke-linejoin="round">
  <g transform="translate(${state === 'quiet' ? 64 : 60} ${64 - 6 * hop}) scale(${ask ? 0.85 : ping ? 0.89 : 0.98}) translate(-64 -64)">
  ${pup(bot, hop, tilt, blink, ping ? 3 : ask ? 2 : 0, ask, ping)}
  </g>${badge}</svg>`
}
const write = (file, data) => {
  fs.mkdirSync(require('node:path').dirname(file), { recursive: true })
  fs.writeFileSync(file, data)
}
const frames = 32,
  delay = [...Array(frames - 1).fill(50), 2050]
const animate = (buffers, width, height) =>
  sharp(Buffer.concat(buffers), {
    raw: {
      width,
      height: height * buffers.length,
      pageHeight: height,
      channels: 4,
    },
  })
const raster = (svg, size) =>
  sharp(Buffer.from(svg)).resize(size).ensureAlpha().raw().toBuffer()
async function render() {
  for (const bot of cast) {
    for (const state of ['quiet', 'unread', 'waiting']) {
      const name = bot[0] + '/' + state
      const still = draw(bot, state, 0, true)
      write('svg/' + name + '.svg', still)
      write(
        'product/' + name + '.png',
        await sharp(Buffer.from(still)).resize(128).png().toBuffer(),
      )
      if (state === 'quiet') continue
      const seq = await Promise.all(
        delay.map((_, i) => raster(draw(bot, state, i / 20), 128)),
      )
      write(
        'product/' + name + '.webp',
        await animate(seq, 128, 128)
          .webp({ lossless: true, delay, loop: 0 })
          .toBuffer(),
      )
      write(
        'gif/' + name + '.gif',
        await animate(seq, 128, 128)
          .gif({ delay, loop: 0, dither: 0 })
          .toBuffer(),
      )
    }
  }
  const board = []
  for (let i = 0; i < frames; i++) {
    const layers = []
    for (const [row, state] of ['quiet', 'unread', 'waiting'].entries()) {
      for (const [col, bot] of cast.entries()) {
        layers.push({
          input: Buffer.from(
            draw(bot, state, i / 20).replaceAll('="256"', '="104"'),
          ),
          left: 125 + col * 114,
          top: 14 + row * 120,
        })
      }
      layers.push({
        input: Buffer.from(
          `<svg width="118" height="120" xmlns="http://www.w3.org/2000/svg"><text x="24" y="72" font-family="Arial" font-weight="bold" font-size="17" fill="${['#c0c5d9', '#ffeb68', '#ff7985'][row]}">${['Quiet', 'Unread', 'Waiting'][row]}</text></svg>`,
        ),
        left: 0,
        top: row * 120,
      })
    }
    board.push(
      await sharp({
        create: { width: 824, height: 372, channels: 4, background: '#202233' },
      })
        .composite(layers)
        .raw()
        .toBuffer(),
    )
  }
  write(
    'Preview.gif',
    await animate(board, 824, 372)
      .gif({ delay, loop: 0, dither: 0 })
      .toBuffer(),
  )
}
render().catch((e) => {
  console.error(e)
  process.exitCode = 1
})
