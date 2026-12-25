const sharp=require('sharp'), fs=require('node:fs'), {states,frame}=require('./motion.cjs')
const dir='Boki-Motion', manifest={version:'0.1',fps:20,frameMs:50,sourceCanvas:512,alpha:'straight',states:{}}
function write(name,data){const path=dir+'/'+name;fs.mkdirSync(require('node:path').dirname(path),{recursive:true});fs.writeFileSync(path,data)}
const anim=(bufs,s)=>sharp(Buffer.concat(bufs),{raw:{width:s,height:s*bufs.length,channels:4,pageHeight:s}})
const pad=i=>String(i).padStart(3,'0')
async function render(k){
 const {frames,loop,poster}=states[k], cols=Math.ceil(Math.sqrt(frames)),rows=Math.ceil(frames/cols)
 const small=[],large=[],tiles=[],min=[512,512,512,512], animOpts={loop:loop?0:1,delay:Array(frames).fill(50)}
 const coords=[]
 for(let i=0;i<frames;i++){
  const svg=frame(k,i)
  if(/NaN|undefined|Infinity/.test(svg))throw Error(k+i)
  const bytes=await sharp(Buffer.from(svg),{density:144}).resize(512).ensureAlpha().raw().toBuffer()
  const pixels=size=>sharp(bytes,{raw:{width:512,height:512,channels:4}}).resize(size)
  let l=512,r=0,t=512,b=0
  for(let j=3;j<bytes.length;j+=4)if(bytes[j]){const x=(j>>2)%512,y=j>>11;l=Math.min(l,x);r=Math.max(r,x);t=Math.min(t,y);b=Math.max(b,y)}
  ;[l,t,511-r,511-b].forEach((a,b)=>min[b]=Math.min(min[b],a))
  coords.push({x:(i%cols)*128,y:Math.floor(i/cols)*128})
  if(loop&&i===0&&frame(k,frames)!==svg)throw Error('loop seam '+k)
  const png=await pixels(512).png().toBuffer()
  write('frames-512/'+k+'/'+pad(i)+'.png',png)
  write('vector/'+k+'/'+pad(i)+'.svg',svg)
  const sm=await pixels(128).png().toBuffer()
  if(!loop)write('product/'+k+'/frames/'+pad(i)+'.png',sm)
  if(i===poster){
   write('product/'+k+'/static.png',sm)
   write('poster/'+k+'.png',png);write('poster/'+k+'.svg',svg)
  }
  tiles.push({input:sm,left:coords[i].x,top:coords[i].y})
  small.push(await pixels(128).raw().toBuffer())
  large.push(await pixels(256).raw().toBuffer())
 }
 const join=await sharp({create:{width:128*cols,height:128*rows,channels:4,background:'#00000000'}}).composite(tiles).png().toBuffer()
 write('sprites/'+k+'.png',join)
 write('sprites/'+k+'.json',JSON.stringify({columns:cols,rows,frameWidth:128,frameHeight:128,positions:coords,frameMs:50},null,2))
 const webp=async(bufs,s)=>anim(bufs,s).webp({lossless:true,effort:3,...animOpts}).toBuffer()
 const low=await webp(small,128)
 if(loop)write('product/'+k+'/loop.webp',low)
 write('webp/'+k+'.webp',await webp(large,256))
 write('gif/'+k+'.gif',await anim(large,256).flatten({background:'#FFFFFF'}).gif({colours:128,dither:0,effort:4,...animOpts}).toBuffer())
 const clip={frames,mode:loop?'loop':'once-hold',durationMs:frames*50,posterFrame:poster,static:'product/'+k+'/static.png',source:loop?'product/'+k+'/loop.webp':'product/'+k+'/frames/{000}.png',sprite:'sprites/'+k+'.png',columns:cols,rows}
 manifest.states[k]=clip
 console.log(k,'margins',min)
 if(Math.min(...min)<16)throw Error('edge '+k)
 for(const ext of ['gif','webp']){
 const meta=await sharp(dir+'/'+ext+'/'+k+'.'+ext,{animated:true}).metadata()
 console.log(ext,meta.width,meta.pages,meta.loop,meta.delay.reduce((x,y)=>x+y,0),meta.hasAlpha)
 }
}
(async()=>{for(const key of Object.keys(states))await render(key)
for(const f of ['idle','working','rig','seated','motion','export'])write('source/'+f+'.cjs',fs.readFileSync(f+'.cjs'))
write('manifest.json',JSON.stringify(manifest,null,2))
})().catch(e=>{console.error(e);process.exitCode=1})
