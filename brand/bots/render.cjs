// Node 24, sharp 0.35.6
const sharp = require('sharp')
const fs = require('node:fs')
const {
  face,
  place,
  group,
  path,
  oval,
  line,
  pair,
  grad,
  expression,
  portrait,
} = require('../boki/artwork/sticker/motions/puppy.cjs')
const { sticker } = require('../boki/artwork/sticker/motions/sticker.cjs')
process.chdir(__dirname)

const cast = ['boki', 'sprout', 'luna', 'momo', 'tide', 'pico']
const coats = {
  sprout: ['fff1ba ffd276 f9a63c', 'ffcf6c f59830 d7641e'],
  luna: ['a7c4dd 7288a8 405374', '859abb 506580 30415c'],
  momo: ['ffffff fffbf2 ffead7', '58627d 30344d 17192c'],
  tide: ['ffce91 ef9550 c55b29', 'b76c48 833e2b 4b271f'],
  pico: ['626885 363c58 212135', '4d5473 34344a 151627'],
}

const round =
  'M-151 13 C-155 -61 -95 -128 0 -128 C95 -128 155 -61 151 13 C179 93 91 137 0 137 C-91 137 -179 93 -151 13Z'
const fluffy =
  'M-146 6 C-131 -77 -89 -120 0 -120 C89 -120 131 -77 146 6 L168 29 L154 28 Q168 43 171 57 L155 53 C149 111 67 137 0 137 C-67 137 -149 111 -155 53 L-171 57 Q-168 43 -154 28 L-168 29Z'
const mirror = (fn) => pair((s) => group(`scale(${s} 1)`, fn(s)))
const bib = path(
  'M-185 37 Q-140 49 -111 27 C-72 -4 -28 34 0 17 C28 34 72 -4 111 27 Q140 49 185 37 V150 H-185Z',
  'white',
)

function ears(id, angles) {
  return mirror((side) => {
    const rotation = angles[side < 0 ? 0 : 1]
    if (id === 'luna' || id === 'pico') {
      const shiba = id === 'pico'
      const outside = shiba
        ? 'M33 -89 Q82 -158 129 -168 C165 -181 170 -101 142 -17Z'
        : 'M28 -88 C48 -118 109 -189 140 -193 C170 -197 177 -75 140 2Z'
      const inside = shiba
        ? 'M68 -93 Q91 -125 131 -145 Q146 -137 127 -54Z'
        : 'M58 -94 Q94 -147 138 -167 Q148 -130 127 -48Z'
      return group(
        `rotate(${rotation} 109 -66)`,
        path(outside, 'ears') +
          path(inside, 'inner') +
          path('M76 -77 L108 -109 L104 -88 L129 -107 L125 -72Z', 'white'),
      )
    }
    const outer =
      id === 'sprout'
        ? 'M57 -94 C92 -129 152 -103 172 -56 C193 -15 211 49 179 86 L183 94 L164 89 Q128 117 103 64Z'
        : id === 'tide'
          ? 'M44 -86 C100 -144 184 -78 191 12 C207 152 127 158 103 64Z'
          : 'M58 -92 C116 -141 181 -77 192 12 C198 88 135 108 113 59Z'
    return group(
      `rotate(${rotation} 114 -66)`,
      path(outer, 'ears') + path('M130 -86 Q169 -63 172 -8 Q157 -56 130 -86', '#ffffff45'),
    )
  })
}

function markings(id) {
  switch (id) {
    case 'sprout':
      return (
        path('M-78 -112 Q-18 -151 31 -125 Q17 -110 -18 -97 L-10 -112Z', '#fff2bd') +
        oval(0, 60, 93, 66, 'vanilla') +
        pair((s) => oval(s * 109, 33, 20, 10, '#f3884e88'))
      )
    case 'luna':
      return (
        mirror(() => path('M0 0 C18 -95 92 -104 113 -28 Q126 -1 170 -12 L180 150 H0Z', 'white')) +
        path('M-19 -119 Q0 -122 19 -119 Q0 -96 0 -59 Q0 -96 -19 -119', 'white') +
        bib
      )
    case 'momo':
      return (
        place(-58, -14, -22, 1, oval(0, 0, 45, 53, 'ears')) +
        oval(63, -113, 39, 36, 'ears') +
        oval(122, 38, 16, 17, 'ears') +
        oval(99, 63, 9, 9, 'ears') +
        oval(-126, 64, 15, 15, 'ears')
      )
    case 'tide':
      return (
        path('M-23 -132 C-16 -66 -18 -18 -63 28 L63 28 C18 -18 16 -66 23 -132Z', 'white') +
        bib +
        oval(0, 65, 84, 70, 'white') +
        mirror(() => oval(49, 32, 5, 4, '#d98952') + oval(62, 41, 4, 4, '#d98952'))
      )
    case 'pico':
      return (
        mirror(() => path('M18 51 Q57 -26 110 22 Q129 39 165 23 L172 132 H18Z', 'tan')) +
        path('M-179 56 Q-95 62 -66 39 Q0 -19 66 39 Q95 62 179 56 V158 H-179Z', 'white') +
        oval(0, 61, 73, 54, 'white')
      )
  }
}

function puppy(id, options) {
  if (id === 'boki') return face(options)
  const silhouette = ['luna', 'pico'].includes(id) ? fluffy : round
  const coat = path(silhouette, 'coat')
  const dark = id === 'pico' || id === 'momo'
  const brow = id === 'pico' || id === 'tide' ? 'tan' : id === 'luna' || id === 'momo' ? 'ears' : 'white'
  const marks = `<clipPath id="face-mask">${coat}</clipPath><g clip-path="url(#face-mask)">${markings(id)}</g>`
  const skull = coat + marks
  const head = ears(id, options.ears) + (silhouette === round ? group('scale(.93 1)', skull) : skull)
  return (
    head +
    group(
      'scale(1.09 1.04)',
      expression({
        ...options,
        brow,
        shadow: '#8d4e282d',
        halo: dark,
      }),
    )
  )
}

function badge(ask, hop, pointed) {
  const sparkle = 'M0 -62 C7 -24 17 -11 56 0 Q14 9 0 62 Q-10 13 -56 0 Q-10 -8 0 -62Z'
  const art = ask
    ? oval(0, 0, 68, 68, '#ffffff') +
      oval(0, 0, 59, 59, 'pink') +
      line('M0 -30 V6', '#ffffff', 15) +
      oval(0, 30, 8, 8, '#ffffff')
    : line(sparkle, '#ffffff', 17) + path(sparkle, 'shine')
  return place(410, pointed ? 105 : 129, ask ? 0 : 9 * hop, 0.96 + 0.065 * hop, art)
}

function draw(id, state, t, still = false) {
  const ping = state === 'unread'
  const ask = state === 'waiting'
  const bump = (at, width) =>
    Math.abs(t - at) < width ? (1 + Math.cos((Math.PI * (t - at)) / width)) / 2 : 0
  const hop = still ? 0 : ping ? bump(0.34, 0.23) + 0.42 * bump(0.76, 0.19) : ask ? bump(0.41, 0.27) : 0
  const tilt = ask ? 8 + (still ? 0 : 6 * bump(0.49, 0.33) - 13 * bump(1.05, 0.31)) : 0
  const blink = still || state === 'quiet' ? 0 : Math.max(bump(0.1, 0.09), bump(1.26, 0.1))
  const corgi = id === 'boki'
  const pointed = id === 'luna' || id === 'pico'
  const [x, y, angle, size] = corgi
    ? [portrait.x, portrait.y, portrait.tilt, portrait.scale]
    : pointed
      ? [256, 286, id === 'luna' ? -4 : 4, 1.18]
      : [256, 257, id === 'momo' ? -5 : 4, 1.115]
  const angle0 = corgi ? portrait.ear : 0
  const art = puppy(id, {
    blink,
    mood: ask ? 'ask' : 'happy',
    pant: hop * 7,
    ears: [angle0 - hop * 5, angle0 + hop * 4],
    gaze: ping ? [6, -7] : ask ? [5, -4] : [0, 0],
  })
  const alert = ping || ask
  const head = place(
    x - (alert ? 3 : 0),
    y + (alert ? 19 : 0) - hop * 24,
    ask ? tilt : angle,
    size * (alert ? 0.9 : 1),
    art,
  )
  const palette = corgi
    ? ''
    : '<defs>' +
      grad('coat', coats[id][0], true) +
      grad('ears', coats[id][1]) +
      grad('tan', 'ffd397 f89e50 d97437') +
      grad('vanilla', 'fffcef fff1cc ffd495', true) +
      '</defs>'
  return sticker(head + (alert ? badge(ask, hop, corgi || pointed) : ''), palette)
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
const raster = (svg, size) => sharp(Buffer.from(svg)).resize(size).ensureAlpha().raw().toBuffer()
async function render() {
  for (const bot of cast) {
    for (const state of ['quiet', 'unread', 'waiting']) {
      const name = bot + '/' + state
      const still = draw(bot, state, 0, true)
      write('svg/' + name + '.svg', still)
      write('../../assets/brand/bots/product/' + name + '.png', await sharp(Buffer.from(still)).resize(128).png().toBuffer())
      if (state === 'quiet') continue
      const seq = await Promise.all(delay.map((_, i) => raster(draw(bot, state, i / 20), 128)))
      write(
        '../../assets/brand/bots/product/' + name + '.webp',
        await animate(seq, 128, 128).webp({ lossless: true, delay, loop: 0 }).toBuffer(),
      )
      write(
        'gif/' + name + '.gif',
        await animate(seq, 128, 128).gif({ delay, loop: 0, dither: 0 }).toBuffer(),
      )
    }
  }
  const width = 932,
    height = 434
  const labels = ['Quiet', 'Unread', 'Waiting']
  const background =
    Buffer.from(`<svg width="${width}" height="${height}" xmlns="http://www.w3.org/2000/svg">
    <rect width="100%" height="100%" fill="#211c19" />
    <g font-family="Arial, sans-serif" font-size="17" font-weight="bold">
      ${cast.map((dog, i) => `<text x="${204 + i * 131}" y="39" fill="#ffedd6" text-anchor="middle">${dog[0].toUpperCase() + dog.slice(1)}</text>`).join('')}
      ${labels.map((label, i) => `<path d="M28 ${56 + i * 122}H904" stroke="#423831"/><text x="31" y="${123 + i * 122}" fill="${['#d8ccc4', '#ffcd70', '#ff9195'][i]}">${label}</text>`).join('')}
    </g>
  </svg>`)
  const board = []
  for (let i = 0; i < frames; i++) {
    const layers = []
    for (const [row, state] of ['quiet', 'unread', 'waiting'].entries()) {
      for (const [col, bot] of cast.entries()) {
        layers.push({
          input: Buffer.from(
            draw(bot, state, i / 20).replace('width="512" height="512"', 'width="104" height="104"'),
          ),
          left: 152 + col * 131,
          top: 65 + row * 122,
        })
      }
    }
    board.push(await sharp(background).composite(layers).ensureAlpha().raw().toBuffer())
  }
  write('Preview.gif', await animate(board, width, height).gif({ delay, loop: 0, dither: 0 }).toBuffer())
}
render().catch((e) => {
  console.error(e)
  process.exitCode = 1
})
