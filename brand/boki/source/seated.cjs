const {head,p,group,el,cut,ease,pulse,deg,n,c,gold,white}=require('./rig.cjs')
function sit(tail,stretch=0,step=0) {
 const f=d=>p(d,c,n,10), l=d=>p(d,'none',n,7)
 const back=group('tail',deg(tail,157,407),f('M159 389C116 370 101 352 92 370C78 398 97 430 144 437Z'))
 const outline='M151 365Q159 306 205 264H307Q353 306 361 365C396 388 395 460 347 461H165C117 460 116 388 151 365Z'
 const bib='M174 298Q176 362 214 370L213 360Q231 388 256 396Q281 388 299 360L298 370Q336 362 338 298'
 const body=group('torso','translate(0 456) scale(1 '+(1+stretch)+') translate(0 -456)',
   p(outline,gold,'none')+p('M135 435Q150 399 203 418H309Q362 399 377 435Q366 461 347 461H165Q146 461 135 435Z',c,'none')+
   p(outline,'none',n,10)+p(bib,c,n,8)+l('M157 459q-3 -10 3 -18M355 459q3 -10 -3 -18'))
 function paw(id,dy,flip=false){
 const offset='translate(0 '+dy+')'
 const limb=p('M166 377Q174 399 187 417C172 449 185 464 208 464H237Q256 464 256 438V410',gold,'none')+
  p('M183 425Q211 397 256 417V438Q256 464 237 464H208Q175 464 183 425Z',c,'none')+
  p('M166 377Q174 399 187 417C172 449 185 464 208 464H237Q256 464 256 438V410','none',n,10)
 return group(id,(flip?'translate(512 0) scale(-1 1) ':'')+offset,limb+l('M211 462q-6 -10 0 -20M235 462q-6 -9 -1 -20'))}
 return back+body+paw('paw-far',-Math.max(0,step))+paw('paw-near',-Math.max(0,-step),true)
}
function question(size,dy,angle){
 return group('question','translate(445 '+(87+dy)+') rotate('+angle+') scale('+Math.max(.001,size)+')',
 p('M-22 -16 C-20 -50 32 -46 23 -14 C18 0 0 -3 0 14','none',gold,15)+el(0,36,8,8,gold))
}
function needs(t){
 const up=pulse(t,0,.13,.38), tilt=1.10*ease(t,.13,.56)-.10*ease(t,.56,.81)
 const q=ease(t,.36,.58)+.105*pulse(t,.44,.58,.73)
 return group('needs-you','translate(-7 0)',sit(3+11*pulse(t,.18,.42,.74),up*.027)+
 head({x:257-16*tilt,y:183+6*up-7*tilt,w:332,angle:-14*tilt+up*3,ear:6*pulse(t,.22,.42,.64),earR:7*pulse(t,.25,.55,.81)+3*tilt,blink:pulse(t,.02,.105,.19),lookY:-.014*tilt,lookX:.013*tilt,brow:3*tilt})+
 question(q,15*(1-q),14-7*tilt))
}
function sparkle(x,y,r){
 return group('spark-'+x,'translate('+x+' '+y+') scale('+Math.max(r,.001)+')',p('M0 -1Q.14 -.18 .84 0Q.13 .2 0 1Q-.15 .2 -.84 0Q-.14 -.17 0 -1Z',gold,'none'))
}
function review(t){
 const arrive=ease(t,0,.61), step=Math.sin(4*Math.PI*t/.66)*(1-ease(t,.39,.67))
 const bounce=pulse(t,.02,.17,.31)*16+pulse(t,.31,.49,.64)*20
 const land=pulse(t,.56,.66,.79), settle=pulse(t,.68,.82,.95)
 const scale=.78+.22*arrive
 const X=256-53*(1-arrive), Y=466-bounce-23*(1-arrive)
 const face=head({x:256+6*step,y:182+land*14-5*settle+3*step,w:332,angle:4*step-4*arrive,
   ear:bounce*.51+7*pulse(t,.46,.58,.7)+4*settle,blink:pulse(t,.60,.665,.72),report:6*step-5*(1-arrive)+4*land+1.5*arrive})
 return group('ready-for-review','translate('+X+' '+Y+') scale('+scale+') translate(-256 -466)',
 sit(5+14*Math.sin(6*Math.PI*t)*(1-ease(t,.68,1)),-.06*land,step*26)+face)+
 sparkle(100,305,27*pulse(t,.55,.68,.88))+sparkle(414,278,30*pulse(t,.65,.78,.98))+sparkle(443,325,14*pulse(t,.72,.84,.995))
}
module.exports={needs,review}
