const sharp = require('sharp')
const path = require('node:path')
const fs = require('node:fs/promises')
const { rasterize } = require('../artwork/sticker/motions/render.cjs')
const { states, scenes, frameMs } = require('../manifest.json')
const preview = require('./preview.cjs')
const exportIcon = require('./icon.cjs')
const root = path.join(__dirname, '..')
const size = 128
const raw = { width: size, height: size, channels: 4 }

function webp(pages, file, loop) {
  const frames = pages.length
  return sharp(Buffer.concat(pages), { raw: { ...raw, height: size * frames, pageHeight: size } })
    .webp({ lossless: true, loop: loop ? 0 : 1, delay: Array(frames).fill(frameMs) })
    .toFile(file)
}

async function render(key, spec) {
  const { frames, columns, rows, posterFrame, source, sprite, mode } = spec
  const pages = (await rasterize(key, [size]))[size]
  const tiles = []
  const positions = []
  for (let i = 0; i < frames; i++) {
    const image = pages[i]
    const x = (i % columns) * size
    const y = Math.floor(i / columns) * size
    positions.push({ x, y })
    tiles.push({ input: image, raw, left: x, top: y })
    if (mode === 'once-hold' || i === posterFrame) {
      const png = await sharp(image, { raw }).png().toBuffer()
      if (i === posterFrame) await fs.writeFile(path.join(root, spec.static), png)
      if (mode === 'once-hold') {
        await fs.writeFile(path.join(root, source.replace('{000}', String(i).padStart(3, '0'))), png)
      }
    }
  }
  if (mode === 'loop') {
    await webp(pages, path.join(root, source), true)
  }
  const canvas = { width: columns * size, height: rows * size, channels: 4, background: '#00000000' }
  await sharp({ create: canvas }).composite(tiles).png().toFile(path.join(root, sprite))
  const grid = { columns, rows, frameWidth: size, frameHeight: size, positions, frameMs }
  await fs.writeFile(path.join(root, sprite.replace(/\.png$/, '.json')), JSON.stringify(grid, null, 2))
  return pages
}

async function main() {
  await exportIcon(root)
  const clips = {}
  for (const [key, spec] of Object.entries(states)) clips[key] = await render(key, spec)
  const dir = path.join(root, '../../assets/brand/boki/product/scenes')
  await fs.mkdir(dir, { recursive: true })
  for (const [key, spec] of Object.entries(scenes)) {
    const pages = (await rasterize(key, [size]))[size]
    await webp(pages, path.join(dir, key + '.webp'), spec.mode === 'loop')
    await sharp(pages[spec.posterFrame], { raw })
      .png()
      .toFile(path.join(dir, key + '.png'))
  }
  await preview(clips, path.join(root, 'Preview.gif'))
}
main().catch((e) => {
  console.error(e)
  process.exitCode = 1
})
