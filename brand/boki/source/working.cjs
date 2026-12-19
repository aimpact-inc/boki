// One stride, from extended suspension to catch, gather and push-off.
module.exports = function working(t,head) {
  const n='#0B1830', c='#FFF5E6', g='#FFAA0B'
  const phase=t*2*Math.PI, {sin,cos}=Math
  const path=(d,fill=c,width=10,ink=n)=>'<path d="'+d+'" fill="'+fill+'" stroke="'+ink+'" stroke-width="'+width+'"/>'
  const layer=(id,content,transform='')=>'<g id="'+id+'" stroke-linecap="round" stroke-linejoin="round" transform="'+transform+'">'+content+'</g>'
  const y=-13*cos(phase)-6*cos(2*phase)
  const pitch=6*sin(phase)
  const x=3*sin(phase-.5)
  const hip=328+y-pitch, shoulder=332+y+pitch
  // Paw travels back during contact. On recovery the elbow folds under the chest.
  function leg(front,far) {
    const a=phase+(far ? .43 : -.20)
    const rootX=(front?266:142)+(far?55:0), rootY=(front?shoulder:hip)+8
    const reach=front?17+49*cos(a): -21-45*cos(a)
    const lift=front? Math.max(0,-sin(a)) : Math.max(0,sin(a))
    const px=rootX+reach, py=410-(far?8:0)-13*cos(a)**2-32*lift+Math.min(0,y)*.50
    const dx=px-rootX, dy=py-rootY
    const elbow=(front?-1:1)*(3+lift*10)+dx*.50
    const d='M-30 1 Q'+(elbow-30)+' '+(dy*.52)+' '+(dx-26)+' '+(dy-12)+
       ' C'+(dx-41)+' '+(dy+31)+' '+(dx+32)+' '+(dy+38)+' '+(dx+33)+' '+(dy+1)+
       ' Q'+(dx+33)+' '+(dy-15)+' '+(dx+22)+' '+(dy-20)+
       ' Q'+(elbow+31)+' '+(dy*.40)+' 31 -2'
    const nails=front?path('M'+(dx+2)+' '+(dy+24)+' q5 -9 0 -17 M'+(dx+18)+' '+(dy+18)+' q4 -8 -2 -16','none',6):''
    const sock='M'+(dx-26)+' '+(dy-12)+d.slice(d.indexOf(' C'),d.lastIndexOf(' Q'))+' Q'+dx+' '+(dy-34)+' '+(dx-26)+' '+(dy-12)+'Z'
    return layer((far?'far':'near')+(front?'-front':'-hind'),path(d,g,0)+path(sock,c,0)+path(d,'none')+nails,'translate('+rootX+' '+rootY+')')
  }
  const tail=layer('tail',path('M5 9C-46 12 -51 -45 -18 -45Q12 -45 14 -6Z'),'translate(145 '+(hip-38)+') rotate('+(-9+18*sin(phase-.8))+')')
  const body=path('M113 '+(hip+10)+' C106 '+(hip-36)+' 141 '+(hip-81)+' 193 '+(hip-68)+' S244 '+(shoulder-64)+' 260 '+(shoulder-67)+' C310 '+(shoulder-62)+' 362 '+(shoulder-15)+' 338 '+(shoulder+28)+' C319 '+(shoulder+76)+' 164 '+(hip+73)+' 132 '+(hip+44)+' Q113 '+(hip+32)+' 113 '+(hip+10)+'Z',g)
  const marks=[0,1,2].map(i=>{
    const z=(t*2+i*.32)%1
    const len=(i===1?54:34)*sin(Math.PI*z)
    return '<g opacity="'+Math.min(1,sin(Math.PI*z)*2)+'">'+path('M'+(78-43*z+(i===0?7:i===1?0:-5)-len*.46)+' '+(296+i*25-y*.24)+'h'+len,'none',12,g)+'</g>'
  }).join('')
  const face=head({x:292+x,y:193-13*cos(phase-.23)-5*cos(2*phase-.38)+pitch,w:300,
    angle:-6+4*sin(phase-.21),ear:16+11*cos(phase-.75)+2*cos(2*phase-.2),
    blink:0,lookX:.022,lookY:.002})
  return layer('working',layer('motion-lines',marks)+layer('body',tail+leg(false,true)+leg(true,true)+body+leg(false,false)+leg(true,false),'translate('+x+' 0)')+face)
}
