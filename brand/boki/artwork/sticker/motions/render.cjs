const sharp = require('sharp')
const fs = require('node:fs')
const { states, frame } = require('./poses.cjs')
const root = __dirname
const { frameMs } = require('../../../manifest.json')
const order = [
  'wiggle',
  'working',
  'welcome',
  'idle',
  'nap',
  'thinking',
  'search',
  'needs-you',
  'ready-for-review',
  'love',
]
const labels = [
  '回头摇尾',
  '执行中',
  '打招呼',
  '待机',
  '小睡',
  '思考中',
  '搜索中',
  '等你决定',
  '查看报告',
  '比心',
]
const raw = (width, height = width) => ({ width, height, channels: 4 })
const gif = (frames, w, h, loop, delay, colours = 256) =>
  sharp(Buffer.concat(frames), {
    raw: { ...raw(w, h * frames.length), pageHeight: h },
  }).gif({
    loop: loop ? 0 : 1,
    delay: Array(frames.length).fill(delay),
    colours,
    dither: 0.05,
    reuse: true,
    effort: 4,
  })
async function rasterize(key, sizes) {
  const [n, loop] = states[key]
  const pages = Object.fromEntries(sizes.map((size) => [size, []]))
  let margin = 512
  if (loop && frame(key, n) !== frame(key, 0)) throw Error(key + ' loop')
  for (let i = 0; i < n; i++) {
    const image = await sharp(Buffer.from(frame(key, i)))
      .ensureAlpha()
      .raw()
      .toBuffer()
    for (let b = 3; b < image.length; b += 4)
      if (image[b] > 64) {
        const x = (b >> 2) % 512,
          y = b >> 11
        margin = Math.min(margin, x, y, 511 - x, 511 - y)
      }
    for (const size of sizes) {
      pages[size].push(
        await sharp(image, { raw: raw(512) })
          .resize(size)
          .raw()
          .toBuffer(),
      )
    }
  }
  if (margin < 12) throw Error(key + ' margin ' + margin)
  console.log(key, 'margin', margin, 'px', n * frameMs, 'ms', loop ? 'loop' : 'once')
  return pages
}
async function render(key) {
  const [n, loop, poster] = states[key]
  const pages = await rasterize(key, [128, 320, 156])
  for (const size of [128, 320]) {
    const output = root + '/' + size + '/' + key + '.gif'
    await gif(pages[size], size, size, loop, frameMs).toFile(output)
    const m = await sharp(output, { animated: true }).metadata()
    if (
      m.width !== size ||
      m.pageHeight !== size ||
      m.delay.reduce((a, b) => a + b, 0) !== n * frameMs ||
      m.loop !== (loop ? 0 : 1) ||
      !m.hasAlpha
    )
      throw Error(key + ' playback ' + JSON.stringify([m.width, m.pageHeight, m.delay, m.loop, m.hasAlpha]))
  }
  await sharp(pages[128][poster], { raw: raw(128) })
    .png()
    .toFile(root + '/static/' + key + '.png')
  return pages[156]
}
async function sheet(layers) {
  const w = 960,
    h = 452
  const labelsSvg = labels
    .map((v, i) => `<text x="${(i % 5) * 188 + 104}" y="${Math.floor(i / 5) * 216 + 209}">${v}</text>`)
    .join('')
  const base = Buffer.from(
    `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}"><rect width="100%" height="100%" rx="26" fill="#fff1da"/><g font-family="Hiragino Sans GB, sans-serif" font-size="18" font-weight="bold" text-anchor="middle" fill="#633727">${labelsSvg}</g></svg>`,
  )
  const pages = []
  for (let i = 0; i < 80; i++) {
    const tiles = layers.map((frames, j) => {
      const [n, loop] = states[order[j]]
      const f = loop ? Math.floor((i * n * Math.round(80 / n)) / 80) % n : Math.min(n - 1, i)
      return { input: frames[f], raw: raw(156), left: (j % 5) * 188 + 26, top: Math.floor(j / 5) * 216 + 23 }
    })
    pages.push(await sharp(base).composite(tiles).ensureAlpha().raw().toBuffer())
  }
  await gif(pages, w, h, true, frameMs).toFile(root + '/Preview.gif')
}
async function main() {
  for (const d of ['128', '320', 'static']) fs.mkdirSync(root + '/' + d, { recursive: true })
  const layers = []
  for (const k of order) layers.push(await render(k))
  await sheet(layers)
}
module.exports = { rasterize }
if (require.main === module)
  main().catch((e) => {
    console.error(e)
    process.exitCode = 1
  })
