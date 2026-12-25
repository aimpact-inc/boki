const sharp = require('sharp')
const {states} = require('./motion.cjs')
const fs = require('node:fs')
const w=720, h=580
const scene = Buffer.from(`<svg xmlns="http://www.w3.org/2000/svg" width="720" height="580">
<rect width="720" height="580" fill="#fff9ef"/>
<g font-family="Arial, sans-serif" fill="#0B1830" font-weight="bold">
<text x="38" y="42" font-size="28">Boki</text>
<text x="682" y="39" font-size="14" text-anchor="end" letter-spacing="2">CORGI  /  02</text>
<path d="M38 58H682" stroke="#e6dfd3"/>
<g text-anchor="middle" font-size="19">
<text x="188" y="294">Idle</text><text x="532" y="294">Working</text>
<text x="188" y="551">Needs you</text><text x="532" y="551">Ready for review</text>
</g></g></svg>`)
async function preview(){
 const layers=[]
 for (const [key,s] of Object.entries(states)){
   const frames=[]
   for(let i=0;i<s.frames;i++)frames.push(await sharp('Boki-Motion/frames-512/'+key+'/'+String(i).padStart(3,'0')+'.png').resize(216).png().toBuffer())
   layers.push(i=>frames[s.loop?i%s.frames:Math.min(i,s.frames-1)])
 }
 const buffers=[]
 for(let i=0;i<80;i++){
   const tiles=layers.map((get,j)=>({input:get(i),left:80+344*(j%2),top:60+257*Math.floor(j/2)}))
   buffers.push(await sharp(scene).composite(tiles).raw().toBuffer())
 }
 await sharp(Buffer.concat(buffers),{raw:{width:w,height:h*80,channels:4,pageHeight:h}}).gif({delay:Array(80).fill(50),loop:0,colours:128,dither:0,effort:3}).toFile('Boki-Motion/Preview.gif')
 fs.copyFileSync('preview.cjs','Boki-Motion/source/preview.cjs')
}
preview().catch(e=>{console.error(e);process.exitCode=1})
