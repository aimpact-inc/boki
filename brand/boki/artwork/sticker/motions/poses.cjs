const { pi, place, path, oval, line, pair, defs, face, paw, tail, bib, spark, heart } = require('./puppy.cjs')
const manifest = require('../../../manifest.json')
const extras = {
  wiggle: [40, true, 4],
  welcome: [40, false, 39],
  search: [48, true, 0],
  thinking: [60, true, 35],
  love: [40, false, 39],
  nap: [80, true, 25],
}
const states = Object.fromEntries(
  Object.entries(manifest.states).map(([key, s]) => [key, [s.frames, s.mode === 'loop', s.posterFrame]]),
)
Object.assign(states, extras)
const { sin, cos, abs, max, min, exp } = Math
const clamp = (t) => min(1, max(0, t))
const ease = (t) => clamp(t) ** 2 * (3 - 2 * clamp(t))
const pop = (t) => (t < 0 ? 0 : t >= 1 ? 1 : 1 - (1 - t) ** 3 * cos(5 * t))
const blink = (i, at) => ease((3 - abs(i - at)) / 2)
function rest(s, i, a) {
  const sleeping = s === 'nap'
  const breath = sin(a)
  const lift = sleeping ? 0 : 60
  const x = sleeping ? 245 : 228,
    y = 316 - lift - 4 * breath
  const nod = sleeping ? 0 : 7 + 1.6 * sin(a)
  const tw = sin(4 * a) * max(0, sin(a))
  const tailAngle = sleeping ? 40 : 37 + 22 * tw
  const earFlick = 15 * exp(-(((i - 53) / 3) ** 2))
  let body =
    tail(415, 320 - lift * 0.37, tailAngle, 1.02) +
    path(
      `M120 402 C101 ${211 - 5 * breath} 296 ${205 - 4 * breath} 392 ${262 - 9 * breath} Q477 306 468 402 Q469 447 390 440 Q208 480 120 402`,
      'fur',
    ) +
    oval(421, 414, 51, 30, 'white') +
    place(214, 315, 0, 1, bib()) +
    place(109, 429, -9, 1.13, paw()) +
    place(296, 433, 9, 1.13, paw()) +
    place(
      x,
      y,
      nod,
      sleeping ? 0.86 : 0.94,
      face({
        blink: sleeping ? -1 : max(blink(i, 21), blink(i, 63)),
        mood: sleeping ? 'soft' : 'happy',
        ears: [sleeping ? 17 : earFlick, sleeping ? 20 : 0],
        pant: 5 * sin(2 * a),
      }),
    )
  if (sleeping)
    for (let k = 0; k < 3; k++) {
      const t = (i / 80 + k / 3) % 1
      body += place(
        233 + 171 * t + 8 * sin(2 * pi * t),
        146 - 101 * t,
        -9,
        sin(pi * t) * 0.95,
        line('M-21 -19 H20 L-20 20 H21', '#ffffff', 26) + line('M-21 -19 H20 L-20 20 H21', 'ink', 12),
      )
    }
  return body
}
const { standing, running } = require('./stride.cjs')
function rear(s, i, a) {
  return s === 'working' ? running(a) : standing(i, a)
}
function report(t) {
  return place(
    256,
    432 - 62 * t,
    9 * (1 - t),
    0.2 + 0.8 * t,
    '<rect x="-103" y="-64" width="206" height="148" rx="18" fill="url(#ink)"/>' +
      '<rect x="-92" y="-53" width="184" height="126" rx="12" fill="url(#paper)"/>' +
      line('M-58 -21 H-2', '#388bd3', 14) +
      line('M-58 10 H58 M-58 39 H31', 'ink', 12),
  )
}
function seated(s, i, a) {
  const wave = s === 'welcome',
    ask = s === 'needs-you',
    read = s === 'ready-for-review'
  const think = s === 'thinking',
    search = s === 'search',
    love = s === 'love'
  const lift = wave ? ease(i / 6) : 0,
    show = read ? pop((i - 2) / 14) : 0
  const tilt = ask ? pop((i - 1) / 14) : 0
  const happy = love ? ease(i / 6) : 0
  const t = think || search ? sin(a) : 0
  const wag = sin(3 * a)
  const x = ask ? 240 - 9 * tilt : wave ? 240 : 256
  const y = ask ? 245 : think ? 254 : love ? 232 : wave ? 224 : 218
  const angle = wave ? -6 * lift : ask ? -15 * tilt : think ? 6 * t : search ? 4 * t : love ? 6 * happy : 3
  const eye = think ? [8 * t, -8] : search ? [5 * t, 0] : [0, 0]
  const expr = {
    gaze: eye,
    blink: love ? happy : max(blink(i, 9), blink(i, 49)),
    wink: wave ? blink(i, 26) : 0,
    mood: think || search ? 'soft' : ask ? 'ask' : 'happy',
    ears: [4 * wag, 4 * wag + tilt * 10],
  }
  const base = oval(252, 375, 137, 84, 'ear') + oval(252, 345, 114, 111, 'fur') + place(252, 312, 0, 1, bib())
  const head = place(x, y + 3 * t - 11 * happy, angle, think ? 0.81 : ask ? 0.84 : 0.93, face(expr))
  let props = '',
    paws = ''
  if (ask)
    props = place(
      425,
      107,
      -8 + 13 * tilt,
      0.12 + 0.88 * tilt,
      line('M-32 -27 C-29 -74 43 -65 35 -21 Q33 -7 14 3 Q-1 11 -1 23', '#fff', 47) +
        oval(-1, 55, 23, 23, '#ffffff') +
        line('M-32 -27 C-29 -74 43 -65 35 -21 Q33 -7 14 3 Q-1 11 -1 23', 'blue', 25) +
        oval(-1, 55, 14, 14, 'blue'),
    )
  if (think)
    for (let k = 0; k < 3; k++) {
      const bounce = max(0, cos(2 * a - 1.12 * k))
      props += oval(190 + 66 * k, 76 - 22 * bounce, 17 + 6 * bounce, 17 + 6 * bounce, 'blue')
    }
  if (read)
    props =
      report(show) + spark(408, 321, 0.84 * pop((i - 12) / 10)) + spark(101, 358, 0.6 * pop((i - 15) / 10))
  if (love)
    props =
      heart(256, 399 - 33 * happy, 1.2 * pop(i / 13)) +
      heart(441, 266 - 80 * ease((i - 12) / 21), 0.58 * pop((i - 12) / 10), 14) +
      heart(71, 272 - 46 * ease((i - 17) / 19), 0.41 * pop((i - 17) / 11), -17)
  if (search) {
    const cx = 312 + 28 * t,
      cy = 218 + 16 * cos(a)
    props = place(
      cx,
      cy,
      -12 + 10 * t,
      1,
      line('M46 48 L102 130', '#fff', 52) +
        line('M46 48 L102 130', 'ink', 33) +
        oval(0, 0, 79, 79, '#fff') +
        oval(0, 0, 72, 72, 'ink') +
        oval(0, 0, 59, 59, 'glass') +
        oval(-14 * t, 0, 32, 36, 'eye') +
        oval(10 - 14 * t, -16, 10, 10, '#fff') +
        line('M-43 -17 Q-38 -34 -22 -39', '#fff', 8),
    )
    paws = place(cx + 103, cy + 105, 27, 0.75, paw())
  }
  for (const side of [-1, 1]) {
    if (side === 1 && search) continue
    if (side === 1 && wave) {
      const r = lift * (15 + 24 * wag)
      paws += place(
        368,
        401,
        r,
        1,
        oval(0, -46 * lift, 39, 30 + 40 * lift, 'leg') + place(0, 32 - 139 * lift, 0, 1.02, paw(lift > 0.52)),
      )
    } else {
      const hold = read ? show : happy
      paws += place(
        252 + side * (72 + hold * (read ? 29 : 13)),
        431 - 47 * hold,
        -side * (6 + hold * 32),
        1 - 0.26 * hold,
        paw(),
      )
    }
  }
  return base + head + props + paws
}
function frame(key, index) {
  const [count, loop] = states[key]
  const i = loop ? index % count : min(count - 1, index)
  const a = (2 * pi * i) / count
  const pose = ['nap', 'idle'].includes(key) ? rest : ['working', 'wiggle'].includes(key) ? rear : seated
  const art = place(256, 256, 0, 0.968, place(-256, -256, 0, 1, pose(key, i, a)))
  return `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="512" height="512"><defs>${defs}<g id="art">${art}</g></defs><use xlink:href="#art" stroke="#fff" stroke-width="28" stroke-linejoin="round"/><use xlink:href="#art"/></svg>`
}
module.exports = { states, frame }
