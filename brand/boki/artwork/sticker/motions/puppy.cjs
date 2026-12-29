const pi = Math.PI
const group = (transform, body) => '<g transform="' + transform + '">' + body + '</g>'
const place = (x, y, r, s, body) => group(`translate(${x} ${y}) rotate(${r}) scale(${s})`, body)
const color = (c) => (c.startsWith('#') ? c : 'url(#' + c + ')')
const path = (d, c) => `<path fill="${color(c)}" d="${d}"/>`
const oval = (x, y, a, b, c) => `<ellipse cx="${x}" cy="${y}" rx="${a}" ry="${b}" fill="${color(c)}"/>`
const line = (d, c, w) =>
  `<path fill="none" stroke="${color(c)}" stroke-width="${w}" stroke-linecap="round" stroke-linejoin="round" d="${d}"/>`
const pair = (fn) => [-1, 1].map(fn).join('')
const grad = (id, colors, radial = false) => {
  const stops = colors.split(' ')
  const tag = radial ? 'radialGradient' : 'linearGradient'
  const axis = radial ? 'cx="32%" cy="18%" r="85%"' : 'x1="0" y1="0" x2="0.27" y2="1"'
  return (
    '<' +
    tag +
    ' id="' +
    id +
    '" ' +
    axis +
    '>' +
    stops.map((c, i) => `<stop offset="${i / (stops.length - 1)}" stop-color="#${c}"/>`).join('') +
    '</' +
    tag +
    '>'
  )
}
const defs = [
  grad('fur', 'ffda83 ffb53d f99a2e', true),
  grad('ear', 'ffc04d ffa12b eb7d1a'),
  grad('inner', 'f28a67 ffb79c ffceb4'),
  grad('white', 'ffffff fffbf7 fbe3cd', true),
  grad('chest', 'e69a58 ffe9c9 fffcf5'),
  grad('leg', 'de781b ffaf34 ffbd63'),
  grad('nose', '70402c 482015 2d100b', true),
  grad('eye', '25100a 36150d 633327'),
  grad('mouth', '260d09 5a2217'),
  grad('tongue', 'ce4234 ff7762 ffa394'),
  grad('pink', 'ff92a4 ff536f d92a4e'),
  grad('ink', '516593 2b3659 20223d'),
  grad('glass', 'e6fcff 9ee7f2 52b7dc'),
  grad('blue', '72dff2 259eee 2465d0'),
  grad('paper', 'ffffff fffefa f5e1c7'),
  grad('shine', 'fffab5 ffc533 f88121'),
].join('')
function ear(side, angle) {
  return group(
    `scale(${side} 1) rotate(${angle} 109 -66)`,
    path('M42 -74 Q84 -153 137 -179 C187 -206 214 -141 207 -86 Q202 -23 141 21Z', 'ear') +
      path('M69 -70 Q111 -146 150 -153 C181 -160 191 -107 184 -74 Q178 -29 129 4Z', 'inner'),
  )
}
function eye(side, closed, gaze, curious, brow, shadow, halo) {
  const h = 21 * (1 - closed)
  const y = -7 + gaze[1]
  const x = 56 * side + gaze[0]
  const open = oval(x, y, 20, h, 'eye') + oval(x + 7, y - h * 0.47, 5.2, 5.2 * (1 - closed), '#fffefa')
  const lid = line(`M${x - 20} ${y + 4} q20 ${closed === -1 ? 21 : -24} 40 0`, 'nose', 10)
  return (
    place(
      51 * side,
      -50 - (curious && side === 1 ? 10 : 0),
      side * 21,
      1,
      oval(0, 3, 16, 9, shadow) + oval(0, 0, 16, 9, brow),
    ) + (halo ? oval(x, y, 23, Math.max(0, h) + 3, '#ffedd6') : '') + (closed < 0 || closed > 0.78 ? lid : open)
  )
}
function expression({ blink = 0, wink = 0, gaze = [0, 0], mood = 'happy', pant = 0, brow = 'white', shadow = '#ef982e', halo = false }) {
  const curious = mood === 'ask',
    happy = mood === 'happy'
  const mouth = happy
    ? path(`M-52 44 Q-34 67 0 52 Q34 67 52 44 C44 ${114 + pant} -44 ${114 + pant} -52 44`, 'mouth') +
      path(`M-27 67 Q0 54 27 67 C26 ${107 + pant} -26 ${107 + pant} -27 67`, 'tongue') +
      path('M-3 61 Q0 60 3 61 L0 75Z', '#dc5146') +
      path('M-53 40 Q-30 69 0 46 Q30 69 53 40 L53 44 Q32 72 0 53 Q-32 72 -53 44Z', '#fffcf7')
    : curious
      ? oval(0, 65, 12, 14, 'mouth')
      : line('M-32 52 Q-19 70 0 55 Q19 70 32 52', 'nose', 6)
  return (
    pair((s) => eye(s, s > 0 && wink ? wink : blink, gaze, curious, brow, shadow, halo)) +
    mouth +
    path('M-24 24 C-24 7 24 7 24 24 C24 36 10 47 0 47 C-10 47 -24 36 -24 24', 'nose')
  )
}
// The menu bar and Bot portrait share the same crop and head angle.
const portrait = { x: 244, y: 286, tilt: 7, scale: 1.085, ear: -8 }
function face(options) {
  const { ears = [0, 0] } = options
  const mask =
    'M-148 24 C-150 -47 -83 -102 0 -102 C83 -102 150 -47 148 24 C157 85 83 137 0 137 C-83 137 -157 85 -148 24Z'
  const cheek =
    'M-150 36 Q-154 34 -159 37 Q-155 25 -146 18 Q-151 16 -153 17 C-139 3 -117 -8 -93 3 C-59 20 -54 26 -25 11 Q0 0 25 11 C54 26 59 20 93 3 C117 -8 139 3 153 17 Q151 16 146 18 Q155 25 159 37 Q154 34 150 36 C154 87 78 137 0 137 C-78 137 -154 87 -150 36Z'
  return (
    ear(-1, ears[0]) +
    ear(1, ears[1]) +
    path(mask, 'fur') +
    path('M-32 -99 Q0 -105 32 -99 C15 -71 16 -22 49 22 L-49 22 C-16 -22 -15 -71 -32 -99', 'white') +
    path(cheek, 'white') +
    expression(options)
  )
}
function paw(pads = false) {
  return (
    oval(0, 0, 47, 40, 'white') +
    (pads
      ? oval(0, 10, 20, 15, 'tongue') +
        [-1, 0, 1].map((k) => oval(k * 21, -17 + 6 * Math.abs(k), 8, 10, 'tongue')).join('')
      : pair((s) => path(`M${s * 12} 19 q0 13 ${s * 7} 18 q${-s * 11} -3 ${-s * 7} -18`, '#efbd8b')))
  )
}
function tail(x, y, r, size) {
  return place(
    x,
    y,
    r,
    size,
    path('M-22 16 Q-42 -28 0 -57 Q44 -29 22 16Z', 'ear') +
      path('M-25 -27 Q-19 -45 0 -57 Q17 -47 25 -27 Q0 -15 -25 -27', 'white'),
  )
}
function bib() {
  return path('M-88 -8 L-75 71 L-55 62 L-29 90 L-20 82 L0 107 L24 81 L34 88 L61 58 L74 65 L87 -8Z', 'chest')
}
function spark(x, y, s, c = 'shine') {
  return s < 0.01 ? '' : place(x, y, 0, s, path('M0 -34 Q6 -6 29 0 Q6 6 0 34 Q-6 6 -29 0 Q-6 -6 0 -34', c))
}
function heart(x, y, s, r = 0) {
  return s < 0.01
    ? ''
    : place(
        x,
        y,
        r,
        s,
        path('M0 52 C-122 -22 -32 -90 0 -43 C32 -90 122 -22 0 52', 'pink') + oval(-32, -28, 10, 7, '#ffcdcf'),
      )
}
module.exports = { pi, group, place, path, oval, line, pair, defs, grad, expression, portrait, face, paw, tail, bib, spark, heart }
