const sharp = require('sharp')
const { states, frameMs } = require('../manifest.json')

module.exports = async function preview(clips, output) {
  const width = 720
  const height = 204
  const keys = Object.keys(states)
  const labels = keys.map((key, i) => `<text x="${i * 180 + 90}" y="179">${key}</text>`).join('')
  const scene = Buffer.from(`<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}">
    <rect width="100%" height="100%" fill="#fff1da" rx="24"/>
    <g font-family="Arial, sans-serif" font-size="16" font-weight="bold" text-anchor="middle" fill="#633727">${labels}</g>
  </svg>`)
  const pages = []
  const length = Math.max(...keys.map((key) => states[key].frames))
  for (let i = 0; i < length; i++) {
    const tiles = keys.map((key, idx) => {
      const { mode, frames } = states[key]
      const f = mode === 'loop' ? i % frames : Math.min(i, frames - 1)
      return {
        input: clips[key][f],
        raw: { width: 128, height: 128, channels: 4 },
        left: 26 + idx * 180,
        top: 18,
      }
    })
    pages.push(await sharp(scene).composite(tiles).raw().toBuffer())
  }
  await sharp(Buffer.concat(pages), {
    raw: { width, height: height * length, channels: 4, pageHeight: height },
  })
    .gif({ delay: Array(length).fill(frameMs), loop: 0, dither: 0.05, effort: 4 })
    .toFile(output)
}
