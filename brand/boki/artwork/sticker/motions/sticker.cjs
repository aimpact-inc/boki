// Keep the white cut edge visible on both light and dark surfaces.
const { defs } = require('./puppy.cjs')
const rim = '#bf804e'
function sticker(art, backdrop = '') {
  const layer = (stroke, width, dy = 0) =>
    `<use xlink:href="#art" transform="translate(0 ${dy})" stroke="${stroke}" stroke-width="${width}" stroke-linejoin="round"/>`
  return `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="512" height="512" viewBox="0 0 512 512">
<defs>${defs}<g id="art">${art}</g></defs>
${backdrop}
${layer(rim, 38, 4)}
${layer(rim, 38)}
${layer('#ffffff', 28)}
${layer('#eeb884', 5)}
<use xlink:href="#art"/>
</svg>`
}
module.exports = { sticker, rim }
