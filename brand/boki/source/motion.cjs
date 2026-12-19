const {head}=require('./rig.cjs'),{needs,review}=require('./seated.cjs')
const states={
 idle:{frames:80,loop:true,poster:0,draw:require('./idle.cjs')},
 working:{frames:16,loop:true,poster:0,draw:require('./working.cjs')},
 'needs-you':{frames:22,loop:false,poster:21,draw:needs},
 'ready-for-review':{frames:32,loop:false,poster:31,draw:review}
}
function frame(key,i){
 const {frames,loop,draw}=states[key]
 const t=loop?(i%frames)/frames:Math.min(i,frames-1)/(frames-1)
 return '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512" stroke-linecap="round" stroke-linejoin="round"><title>Boki / '+key+'</title>'+draw(t,head)+'</svg>'
}
module.exports={states,frame}
if(require.main===module)process.stdout.write(frame(process.argv[2]||'idle',Number(process.argv[3]||0)))
