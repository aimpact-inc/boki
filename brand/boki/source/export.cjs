// Node 24, sharp 0.35.6. Rewrites every picture made from pups.cjs.
const fs = require('node:fs')
const path = require('node:path')
const sharp = require('sharp')
const { dogs, face, body, color } = require('./pups.cjs')

const brand = path.resolve(__dirname, '../..')
// The drawings move at 10 fps; the app counts 50 ms frames, so each drawing lasts two.
const FRAME_MS = 50
const states = {
  idle: { frames: 80, loop: true, poster: 0, title: 'Idle' },
  working: { frames: 16, loop: true, poster: 0, title: 'Working' },
  'needs-you': { frames: 22, loop: false, poster: 21, title: 'Needs you' },
  'ready-for-review': { frames: 32, loop: false, poster: 31, title: 'Ready for review' },
}
const portraits = { quiet: 1, unread: 36, waiting: 36 }

/** The drawing as RGBA in a square of `side`, every square of it the same whole size. */
function raster(grid, name, side) {
  const unit = Math.floor(side / grid.size), edge = (side - unit * grid.size) / 2
  const out = Buffer.alloc(side * side * 4)
  grid.each((x, y, cell) => {
    const hex = color(name, cell)
    const rgba = [1, 3, 5, 7].map((i) => (i < hex.length ? parseInt(hex.slice(i, i + 2), 16) : 255))
    for (let j = 0; j < unit; j++)
      for (let i = 0; i < unit; i++)
        out.set(rgba, ((edge + y * unit + j) * side + edge + x * unit + i) * 4)
  })
  return out
}

function write(name, data) {
  const file = path.join(brand, name)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, data)
}

const still = (pixels, width, height = width) => sharp(pixels, { raw: { width, height, channels: 4 } })
const png = (pixels, side) => still(pixels, side).png({ compressionLevel: 9 }).toBuffer()

/** Lossless loop; a frame equal to the last one makes that one longer. */
function loop(frames, side, ms) {
  const pages = [], delay = []
  for (const frame of frames) {
    if (pages.length && pages.at(-1).equals(frame)) delay[delay.length - 1] += ms
    else {
      pages.push(frame)
      delay.push(ms)
    }
  }
  return sharp(Buffer.concat(pages), {
    raw: { width: side, height: side * pages.length, channels: 4, pageHeight: side },
  })
    .webp({ lossless: true, effort: 6, loop: 0, delay })
    .toBuffer()
}

async function motion(key) {
  const { frames, loop: loops, poster } = states[key]
  const draw = (i, side) => raster(body(key, Math.floor(i / 2)), 'boki', side)
  const all = Array.from({ length: frames }, (_, i) => i)
  const dir = `boki/product/${key}`
  // 288 px is 96 pt on a phone's densest screen, the largest he is shown.
  write(`${dir}/static.png`, await png(draw(poster, 288), 288))
  if (loops) write(`${dir}/loop.webp`, await loop(all.map((i) => draw(i, 288)), 288, FRAME_MS))
  else
    for (const i of all)
      write(`${dir}/frames/${String(i).padStart(3, '0')}.png`, await png(draw(i, 288), 288))

  const columns = Math.ceil(Math.sqrt(frames)), rows = Math.ceil(frames / columns)
  const positions = all.map((i) => ({ x: (i % columns) * 144, y: Math.floor(i / columns) * 144 }))
  const tiles = positions.map(({ x, y }, i) => ({
    input: draw(i, 144), raw: { width: 144, height: 144, channels: 4 }, left: x, top: y,
  }))
  const sheet = sharp({ create: { width: 144 * columns, height: 144 * rows, channels: 4, background: '#00000000' } })
  write(`boki/sprites/${key}.png`, await sheet.composite(tiles).png({ compressionLevel: 9 }).toBuffer())
  write(
    `boki/sprites/${key}.json`,
    JSON.stringify({ columns, rows, frameWidth: 144, frameHeight: 144, positions, frameMs: FRAME_MS }, null, 2) + '\n',
  )
  return {
    frames, mode: loops ? 'loop' : 'once-hold', durationMs: frames * FRAME_MS, posterFrame: poster,
    static: `product/${key}/static.png`,
    source: loops ? `product/${key}/loop.webp` : `product/${key}/frames/{000}.png`,
    sprite: `sprites/${key}.png`, columns, rows,
  }
}

async function portrait(name) {
  for (const [state, count] of Object.entries(portraits)) {
    const frames = Array.from({ length: count }, (_, f) => raster(face(name, state, f), name, 128))
    write(`bots/product/${name}/${state}.png`, await png(frames[count > 1 ? 15 : 0], 128))
    if (count > 1) write(`bots/product/${name}/${state}.webp`, await loop(frames, 128, 100))
  }
}

/** A GIF of `count` frames of 100 ms on a plain ground; `draw` gives each frame's tiles. */
async function preview(file, width, height, count, ground, draw) {
  const base = await sharp(Buffer.from(ground)).ensureAlpha().raw().toBuffer()
  const pages = []
  for (let f = 0; f < count; f++) {
    const tiles = draw(f).map(({ pixels, side, left, top }) => ({
      input: pixels, raw: { width: side, height: side, channels: 4 }, left, top,
    }))
    pages.push(await still(base, width, height).composite(tiles).raw().toBuffer())
  }
  const gif = sharp(Buffer.concat(pages), { raw: { width, height: height * count, channels: 4, pageHeight: height } })
  write(file, await gif.gif({ delay: Array(count).fill(100), loop: 0, colours: 128, dither: 0 }).toBuffer())
}

async function main() {
  for (const dir of ['boki/product', 'boki/sprites', 'bots/product'])
    fs.rmSync(path.join(brand, dir), { recursive: true, force: true })

  const manifest = { version: '0.2', fps: 1000 / FRAME_MS, frameMs: FRAME_MS, sourceCanvas: 288, alpha: 'straight', states: {} }
  for (const key of Object.keys(states)) manifest.states[key] = await motion(key)
  write('boki/manifest.json', JSON.stringify(manifest, null, 2) + '\n')
  for (const name of Object.keys(dogs)) await portrait(name)

  const entries = Object.entries(states)
  const words = entries.map(([, s], i) => `<text x="${188 + 344 * (i % 2)}" y="${290 + 266 * (i >> 1)}">${s.title}</text>`)
  await preview(
    'boki/Preview.gif', 720, 570, 40,
    `<svg xmlns="http://www.w3.org/2000/svg" width="720" height="570"><rect width="720" height="570" fill="#fff9ef"/><g font-family="Arial, sans-serif" font-size="19" font-weight="bold" fill="#3B1E22" text-anchor="middle">${words.join('')}</g></svg>`,
    (f) =>
      entries.map(([key, s], i) => ({
        pixels: raster(body(key, s.loop ? f % (s.frames / 2) : Math.min(f, s.frames / 2 - 1)), 'boki', 288),
        side: 288, left: 44 + 344 * (i % 2), top: 270 * (i >> 1) - (i > 1 ? 18 : 0),
      })),
  )
  await preview(
    'bots/Preview.gif', 960, 450, 36,
    '<svg xmlns="http://www.w3.org/2000/svg" width="960" height="450"><rect width="960" height="225" fill="#f7f7f6"/><rect y="225" width="960" height="225" fill="#141413"/></svg>',
    (f) =>
      Object.keys(dogs).flatMap((name, i) =>
        ['unread', 'waiting'].map((state, row) => ({
          pixels: raster(face(name, state, f), name, 128), side: 128, left: 16 + 160 * i, top: 48 + 225 * row,
        })),
      ),
  )
}

main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
