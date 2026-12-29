const sharp = require('sharp')
const path = require('node:path')
const fs = require('node:fs/promises')
const { face, place } = require('../artwork/sticker/motions/puppy.cjs')
const { sticker } = require('../artwork/sticker/motions/sticker.cjs')

const yellow = `<defs><linearGradient id="sun" x2="0" y2="1">
<stop stop-color="#fff2a8"/><stop offset="1" stop-color="#ffcb30"/>
</linearGradient></defs>
<rect width="512" height="512" fill="url(#sun)"/>`

module.exports = async function exportIcon(root) {
  const art = (scale) => place(244, 286, 7, scale, face({ ears: [-8, -8] }))
  await fs.writeFile(path.join(root, 'icon.svg'), sticker(art(1.02), yellow))
  await sharp(Buffer.from(sticker(art(1.085))))
    .resize(128)
    .png()
    .toFile(path.join(root, 'product/tray.png'))
}
