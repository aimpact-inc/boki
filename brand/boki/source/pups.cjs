// The pixel dogs, one character per square.
//
// c coat, l light coat, i inner ear, T tan mark, E dark ear or spot, d ear that is one shade darker.
// `stamp` adds the light from the top left (h, d, m) and the outline (o).
const dogs = {
  boki: {
    ear: 'corgi', eye: 5, top: 15,
    colors: { c: '#F9A01F', h: '#FFC24D', d: '#CF7418', l: '#FFF4DF', m: '#EBCFA6', i: '#FFC9A8', o: '#3B1E22' },
  },
  // Golden retriever
  sprout: {
    ear: 'long', eye: 4, top: 6, mouth: 'pant',
    colors: { c: '#F5C260', h: '#FFE197', d: '#D4943F', l: '#FFF3D2', m: '#EFD09A', o: '#55301F' },
  },
  // Husky
  luna: {
    ear: 'point', eye: 5, top: 12,
    colors: { c: '#7488B4', h: '#9FB1D6', d: '#5A6C98', l: '#FFFFFF', m: '#D3DBEA', i: '#F2B4B4', o: '#28304E' },
  },
  // Dalmatian. The outline is light enough to hold the black ears on a dark sidebar.
  momo: {
    ear: 'black', eye: 4, top: 6, spots: true,
    colors: { c: '#FBF8F3', h: '#FFFFFF', d: '#D8D3D6', E: '#33364A', o: '#6A7092' },
  },
  // Dachshund
  tide: {
    ear: 'long', eye: 4, top: 5,
    colors: { c: '#B4653F', h: '#D68A5A', d: '#A4573C', l: '#F6BE86', m: '#D69660', o: '#3B1A20' },
  },
  // Black Shiba, outlined like the dalmatian
  pico: {
    ear: 'point', eye: 5, top: 12,
    colors: { c: '#474D70', h: '#6D76A2', d: '#393E5C', l: '#FFF1DE', m: '#E6CBB2', i: '#F2A7A0', T: '#F4A95C', o: '#7079A8' },
  },
}

const shared = {
  k: '#1E1420', // eyes, nose, mouth
  w: '#FFFFFF', // glint, speech bubble
  K: '#FFFFFF', // keyhole
  r: '#B5304A', t: '#FF8B95', // mouth, tongue
  R: '#E5484D', // badge
  y: '#FFD23F', Y: '#FFF6C9', // star, report, speed lines
  L: '#8A4B12', // lines on the report
  e: '#241B2F', // speech bubble's edge
  x: '#1E142030', // shadow
}

// Right half of each head, from the middle outwards; the left half mirrors it.
const heads = {
  boki: `
lcccc......
lccccccc...
lcccccccc..
lccccccccc.
lccccccccc.
llccccccccc
llccccccccc
lllcccccccc
lllllcccccc
llllllllccc
llllllllccc
llllllllcc.
llllllllc..
lllllll....`,
  sprout: `
cccc.......
cccccc.....
cccccccc...
ccccccccc..
ccccccccc..
cccccccccc.
cccccccccc.
cccccccccc.
cccccccccc.
cccccccccc.
cccccccccc.
lccccccccc.
llllcccccc.
llllllcccc.
lllllllccc.
lllllllccc.
lllllllcc..
llllllcc...
lllllcc....
llll.......`,
  luna: `
cccccc......
cccccccc....
cccclllccc..
cccllllllcc.
cclllllllcc.
cclllllllccc
ccllllllllcc
lcllllllllc.
lllllllllll.
llllllllllll
llllllllllll
lllllllllll.
llllllllll..
lllllll.....`,
  momo: `
cccc.......
cccccc.....
ccccccc....
cccccccc...
cccccccc...
ccccccccc..
ccccccccc..
ccccccccc..
ccccccccc..
ccccccccc..
ccccccccc..
ccccccccc..
ccccccccc..
ccccccccc..
ccccccccc..
cccccccc...
cccccccc...
ccccccc....
cccccc.....
cccc.......`,
  tide: `
cccc.......
cccccc.....
ccccccc....
cccccccc...
cccccccc...
ccclccccc..
cccllcccc..
ccccccccc..
ccccccccc..
ccccccccc..
ccccccccc..
llccccccc..
lllllcccc..
lllllllcc..
lllllllcc..
lllllllc...
lllllllc...
lllllll....
llllll.....
llll.......`,
  pico: `
cccccc......
cccccccc....
ccccTTccc...
ccccTTcccc..
cccccccccc..
ccccccccccc.
ccccccccccc.
lccccccccTT.
lllccccTTTl.
llllllllllll
llllllllllll
lllllllllll.
llllllllll..
lllllll.....`,
}

// Ears, the side next to the head on the left. `at` counts from the head's middle and top.
const ears = {
  corgi: {
    at: [2, -9],
    art: `
....cc..
...cccc.
...ciic.
..cciicc
..ciiicc
..ciiicc
.cciiicc
.ciiiicc
cciiiccc
cccicccc
cccccccc`,
    // Boki's own right ear carries the keyhole. Never mirror it.
    keyhole: `
....cc..
...cccc.
..cccccc
..ccKKKc
..ccKKKc
..cccKcc
.ccccKcc
.cccKKKc
.ccccccc
cccccccc
cccccccc`,
    folded: { at: [3, -5], art: `
..ccccc...
.cccccccc.
cccccccccc
cccccciiic
ccccc.ciic
ccccc..cc.
cccccc....` },
    back: { at: [8, 2], art: `
...ccccc..
ccccciiccc
ccciiiicc.
cccccccc..` },
  },
  point: {
    at: [3, -5],
    art: `
....cc.
...cccc
..cciic
.cciiic
ccciiic
ccccicc
ccccccc
.cccccc`,
  },
  long: {
    at: [8, 1], hangs: true,
    art: `
.ddd..
ddddd.
dddddd
dddddd
dddddd
dddddd
dddddd
dddddd
dddddd
dddddd
dddddd
.ddddd
.ddddd
.ddddd
.dddd.
..dd..`,
  },
  black: {
    at: [7, 1], hangs: true,
    art: `
.EEE..
EEEEE.
EEEEEE
EEEEEE
EEEEEE
EEEEEE
EEEEEE
.EEEEE
.EEEEE
.EEEE.
..EE..`,
  },
}

// Left, top and size of each spot on the dalmatian, clear of the eyes and the mouth.
const spots = [
  [-6, 2, 3], [1, 1, 2], [5, 4, 2], [-1, 5, 2], [-8, 7, 2], [7, 8, 2],
  [-8, 13, 3], [5, 15, 3], [-3, 17, 2], [4, 1, 1], [-2, 1, 1],
]

const eyes = {
  open: { dy: 0, art: `
.kk.
kwkk
kkkk
.kk.` },
  wide: { dy: -1, art: `
.kkk.
kwwkk
kwkkk
kkkwk
.kkk.` },
  shut: { dy: 2, art: `
kkkk` },
  smile: { dy: 1, art: `
.kkk.
k...k` },
}

const nose = `
kkkk
.kk.`

const mouths = {
  closed: `
k..kk..k
.kk..kk.`,
  pant: `
k..kk..k
.kkkkkk.
..kttk..
...kk...`,
  open: `
k..kk..k
.kkkkkk.
..krrk..
..kttk..
...kk...`,
}

const tails = [`
..cll
.cccll
ccccl
ccc..`, `
.cll.
cclll
ccccl
ccc..`]

const icons = {
  badge: `
..RRR..
.RRwRR.
RRRwRRR
RRRwRRR
RRRRRRR
.RRwRR.
..RRR..`,
  star: `
..y..
..Y..
yYwYy
..Y..
..y..`,
  spark: `
.y.
ywy
.y.`,
  report: `
.yyyyyyyyyy.
yyyyyyyyyyyy
yyLLLLLLLyyy
yyyyyyyyyyyy
yyLLLLLyyyyy
yyyyyyyyyyyy
.yyyyyyyyyy.`,
  question: `
.eee.
e...e
...ee
..ee.
.....
..e..`,
}

const rows = (art) => art.split('\n').slice(1)
const around = [[1, 0], [-1, 0], [0, 1], [0, -1]]

class Grid {
  constructor(size) {
    this.size = size
    this.cells = Array(size * size).fill('')
  }
  inside(x, y) {
    return x >= 0 && y >= 0 && x < this.size && y < this.size
  }
  get(x, y) {
    return this.inside(x, y) ? this.cells[y * this.size + x] : ''
  }
  set(x, y, cell) {
    if (this.inside(x, y)) this.cells[y * this.size + x] = cell
  }
  art(art, x, y, mirrored = false) {
    rows(art).forEach((row, j) =>
      [...row].forEach((cell, i) => {
        if (cell !== '.') this.set(mirrored ? x - i : x + i, y + j, cell)
      }),
    )
    return this
  }
  box(x, y, w, h, cell) {
    for (let j = 0; j < h; j++) for (let i = 0; i < w; i++) this.set(x + i, y + j, cell)
    return this
  }
  each(visit) {
    this.cells.forEach((cell, at) => {
      if (cell) visit(at % this.size, Math.floor(at / this.size), cell)
    })
  }
}

/** Puts `part` on `to` inside an outline, as it is. */
function outline(to, part, edge = 'o') {
  part.each((x, y) => {
    for (const [i, j] of around) if (!part.get(x + i, y + j)) to.set(x + i, y + j, edge)
  })
  part.each((x, y, cell) => to.set(x, y, cell))
}

/** Puts `part` on `to` inside an outline, lit from the top left. */
function stamp(to, part) {
  const lit = new Grid(part.size)
  part.each((x, y, cell) => {
    const up = part.get(x, y - 1), left = part.get(x - 1, y)
    const down = part.get(x, y + 1), right = part.get(x + 1, y)
    const far = part.get(x, y + 2)
    let tone = cell
    if (cell === 'c') {
      if (!down || !right || (!far && !part.get(x + 1, y + 1))) tone = 'd'
      else if (!up || (!left && far)) tone = 'h'
    } else if (cell === 'l' && (!down || !right)) tone = 'm'
    else if (cell === 'd' && !up) tone = 'c'
    lit.set(x, y, tone)
  })
  outline(to, lit)
}

// Room around a head while it is put together, so a raised ear is never cut before it is shaded.
const PAD = 8

/** Draws a dog's head with its middle at `cx` and its top row at `top`. */
function head(grid, name, cx, top, q) {
  const dog = dogs[name], ear = ears[dog.ear]
  // A tilt slides whole squares, so nothing turns blurry and the eyes stay one square apart.
  const lean = (x) => (q.tilt ? Math.round((x - cx + 0.5) * 0.11 + 0.33) : 0)
  const slide = (y) => (q.tilt ? Math.round((y - top - 7) * 0.11) : 0)
  const layer = () => new Grid(grid.size + 2 * PAD)
  const settle = (raw) => {
    const out = new Grid(grid.size)
    for (let y = 0; y < grid.size; y++)
      for (let x = 0; x < grid.size; x++) {
        const from = y - lean(x)
        const cell = raw.get(x + slide(from) + PAD, from + PAD)
        if (cell) out.set(x, y, cell)
      }
    // A square left hanging by the slide.
    if (q.tilt)
      out.each((x, y) => {
        if (around.filter(([i, j]) => out.get(x + i, y + j)).length < 2) out.set(x, y, '')
      })
    return out
  }
  const putEars = (raw) => {
    for (const [side, up] of [[1, q.earR], [-1, q.earL]]) {
      let { at, art } = ear
      if (up < 0 && ear.back) ({ at, art } = ear.back)
      else if (side > 0 && q.folded && ear.folded) ({ at, art } = ear.folded)
      else {
        at = [at[0], at[1] - (up > 0 ? 1 : 0)]
        if (side < 0 && ear.keyhole) art = ear.keyhole
      }
      raw.art(art, PAD + (side > 0 ? cx + at[0] : cx - 1 - at[0]), PAD + top + at[1], side < 0)
    }
  }

  const skull = layer()
  if (!ear.hangs) putEars(skull)
  skull.art(heads[name], PAD + cx, PAD + top).art(heads[name], PAD + cx - 1, PAD + top, true)
  if (dog.spots)
    for (const [left, y, n] of spots)
      new Grid(n).box(0, 0, n, n, 'E').each((i, j) => {
        const inner = left > 0 ? 0 : 2
        const corner = n === 3 && ((i === inner && j === 0) || (i === 2 - inner && j === 2))
        const at = [PAD + cx + left + i, PAD + top + y + j]
        if (!corner && skull.get(...at) === 'c') skull.set(...at, 'E')
      })
  stamp(grid, settle(skull))
  if (ear.hangs) {
    const hanging = layer()
    putEars(hanging)
    stamp(grid, settle(hanging))
  }

  // Heads with hanging ears are taller, so their faces sit lower.
  const down = ear.hangs ? 4 : 0
  const feature = (art, x, y, mirrored = false) => {
    const half = rows(art)[0].length >> 1
    const at = [cx + x - slide(top + y), top + y + lean(cx + x)]
    grid.art(art, at[0] + (mirrored ? half : -half), at[1], mirrored)
  }
  const eye = eyes[q.eye], even = rows(eye.art)[0].length % 2 === 0 ? 1 : 0
  const look = q.look ? 1 : 0
  // Both glints are on the left: the light does not mirror.
  feature(eye.art, dog.eye + look, 4 + down - look + eye.dy)
  feature(eye.art, -dog.eye - 1 + even + look, 4 + down - look + eye.dy)
  if (q.worried) {
    feature('\noo..', dog.eye, 1 + down)
    feature('\noo..', -dog.eye - 1, 1 + down, true)
  }
  grid.art(nose, cx + look - 2, top + 8 + down)
  grid.art(mouths[q.mouth ?? dog.mouth ?? 'closed'], cx + look - 4, top + 10 + down)
}

const still = { hop: 0, earL: 0, earR: 0, eye: 'open' }

const faces = {
  quiet: () => ({}),
  // Hops twice, looks up, then waits with a star.
  unread(f) {
    const flick = f > 11 && f < 14 ? 1 : 0
    return {
      hop: [0, 1, 3, 3, 1, 0, 1, 2, 1, 0][f] ?? 0,
      look: true,
      earL: flick,
      earR: f < 10 ? 1 : flick,
      eye: f === 20 || f === 30 ? 'shut' : 'open',
      badge: f < 2 ? 'spark' : 'star',
    }
  },
  // Tilts its head and asks.
  waiting: (f) => ({
    tilt: !(f < 12 && Math.floor(f / 2) % 2),
    folded: true,
    worried: true,
    eye: f === 22 ? 'shut' : 'wide',
    hop: f < 3 ? 1 : 0,
    badge: 'badge',
  }),
}

/** A portrait, 32 squares wide. */
function face(name, state, f) {
  const grid = new Grid(32), q = { ...still, ...faces[state](f) }
  head(grid, name, 16, dogs[name].top - q.hop, q)
  const badges = { spark: [26, 1], star: [25, 1], badge: [23, 1] }
  if (q.badge) outline(grid, new Grid(32).art(icons[q.badge], ...badges[q.badge]))
  return grid
}

const bodies = {
  // Lies down and wags now and then.
  idle: (f) => ({
    lying: true,
    breath: f < 20 ? 1 : 0,
    hop: f < 20 ? 1 : 0,
    tail: f > 4 && f < 16 ? f % 2 : 0,
    earR: f === 26 || f === 28 ? 1 : 0,
    eye: f === 12 || f === 33 ? 'shut' : 'open',
  }),
  // Four strides: stretched, falling, gathered, rising.
  working(f) {
    const step = f % 4
    return {
      ...[
        { jump: 4, stretch: 3, feet: [-5, -4, 4, 4] },
        { jump: 2, stretch: 1, hop: -1 },
        { stretch: -3, feet: [5, 3, -5, -3] },
        { jump: 2, hop: 1 },
      ][step],
      ahead: 1,
      earL: step % 3 ? 0 : 1,
      earR: step % 3 ? 0 : 1,
      tail: step % 2,
      mouth: 'open',
      speed: step,
    }
  },
  // Pricks its ears, tilts its head, one ear folds, then the question.
  'needs-you': (f) =>
    f < 2
      ? { earL: 1, earR: 1, hop: 1 }
      : { tilt: true, folded: true, eye: 'wide', worried: f > 3, question: f > 3, drop: f === 4 ? 1 : 0 },
  // Jumps up with the report and holds it out.
  'ready-for-review'(f) {
    if (f < 2) return { hop: -2, earL: -1, earR: -1, eye: 'smile' }
    if (f < 7)
      return {
        jump: [2, 4, 4, 3, 1][f - 2], airborne: true, earL: 1, earR: 1, eye: 'smile',
        tail: f % 2, report: true, stars: f > 3,
      }
    if (f < 8) return { hop: -1, breath: -1, eye: 'smile', report: true }
    return { tail: f % 2, report: true, stars: f < 12 }
  },
}

/** Boki from nose to tail, 48 squares wide with three kept clear on every side. */
function body(state, f) {
  const q = {
    ...still, jump: 0, stretch: 0, breath: 0, tail: 0, ahead: 0, feet: [0, 0, 0, 0], ...bodies[state](f),
  }
  const grid = new Grid(42), part = () => new Grid(42)
  const front = 14, floor = 39, long = 18 + q.stretch, tall = 10 + q.breath
  const leg = q.lying ? 1 : 3, ground = floor - q.jump, back = ground - leg - tall
  const air = q.airborne ? 1 : 0

  grid.box(front - 8, floor + 1, long + 10, 1, 'x').box(front - 5, floor + 2, long + 4, 1, 'x')
  if (!q.lying)
    stamp(
      grid,
      part()
        .box(front + 1 + q.feet[1] - air, ground - leg - 2, 3, leg + 2, 'd')
        .box(front + long - 9 + q.feet[3] + air, ground - leg - 2, 3, leg + 2, 'd'),
    )
  stamp(grid, part().art(tails[q.tail], front + long - 2, back + 1))

  const trunk = part(), wide = long + 7
  for (let y = 0; y < tall; y++) {
    const round = y === 0 || y === tall - 1 ? 2 : y === 1 || y === tall - 2 ? 1 : 0
    for (let x = round; x < wide - round; x++) {
      const chest = x < 9 - Math.abs(y - tall * 0.6) * 0.5 || (y >= tall - 2 && x < wide * 0.5)
      const rump = x > wide - 6 && y > tall * 0.4 && x - wide + 6 > (tall - y) * 0.3 - 1
      trunk.set(front - 7 + x, back + y, chest || rump ? 'l' : 'c')
    }
  }
  if (q.lying) trunk.box(front - 8, ground - 2, 5, 2, 'l').box(front + long - 7, ground - 2, 6, 2, 'l')
  else
    trunk
      .box(front - 5 + q.feet[0] - 2 * air, ground - leg - 1, 3, leg + 1, 'l')
      .box(front + long - 5 + q.feet[2] + air, ground - leg - 1, 3, leg + 1, 'c')
      .box(front + long - 5 + q.feet[2] + air, ground - 2, 3, 2, 'l')
  stamp(grid, trunk)

  const cx = front - q.ahead, top = Math.min(floor - 14, back - 9 - q.hop)
  head(grid, 'boki', cx, top, q)

  if (q.speed !== undefined)
    [[11, 5], [16, 4], [21, 5]].forEach(([y, n], i) =>
      grid.box(front + 18 + (i === 1 ? 10 : 8) - ((q.speed + i * 2) % 4), floor - 27 + y, n, 1, 'y'),
    )
  if (q.report) outline(grid, part().art(icons.report, cx - 6, top + 10), 'k')
  if (q.question) {
    const x = cx + 14, y = Math.max(1, top - 12) - 1 + q.drop
    const bubble = part().box(x, y, 9, 10, 'w').box(x + 1, y + 10, 2, 1, 'w').box(x + 1, y + 11, 1, 1, 'w')
    for (const [i, j] of [[0, 0], [8, 0], [0, 9], [8, 9]]) bubble.set(x + i, y + j, '')
    outline(grid, bubble, 'e')
    grid.art(icons.question, x + 2, y + 2)
  }
  if (q.stars) grid.art(icons.spark, cx + 14, Math.max(0, top - 6) + 1).art(icons.star, cx - 18, Math.max(0, top - 3))
  const framed = new Grid(48)
  grid.each((x, y, cell) => framed.set(x + 3, y + 3, cell))
  return framed
}

const color = (name, cell) => dogs[name].colors[cell] ?? shared[cell]

module.exports = { dogs, face, body, color }
