const n='#0B1830',c='#FFF5E6',gold='#FFAA0B',white='#FFFFFF'
const p=(d,f=c,s=n,w=8)=>'<path d="'+d+'" fill="'+f+'" stroke="'+s+'" stroke-width="'+w+'"/>'
const el=(x,y,w,h,f=n)=>'<ellipse cx="'+x+'" cy="'+y+'" rx="'+w+'" ry="'+h+'" fill="'+f+'"/>'
const group=(id,tr,body)=>'<g id="'+id+'" transform="'+tr+'">'+body+'</g>'
const cut=(v,a=0,b=1)=>Math.min(b,Math.max(a,v))
const ease=(t,a,b)=>{let u=cut((t-a)/(b-a));return u*u*(3-2*u)}
const pulse=(t,a,b,d)=>ease(t,a,b)-ease(t,b,d)
const deg=(a,x,y)=>'rotate('+a+' '+x+' '+y+')'
const flip=(s)=>'translate(256 0) scale(-1 1) '+s
const earPath='M36 124C11 103 5 40 20 9C35 -21 67 5 111 62L66 119Z'
const lock='M41 59A14 14 0 1 1 55 59L61 81Q62 84 59 84H37Q34 84 35 81Z'
function head({x=256,y=180,w=322,angle=0,ear=0,blink=0,lookX=0,lookY=0,brow=0,report=null,earR=ear}={}){
 const S=w/250
 const ears=group('ear-gold',deg(-ear*.42,65,104),p(earPath,gold)+p(lock,white,'none'))+
   group('ear-peach',flip(deg(-earR*.42,65,104)),p(earPath,gold)+p('M28 93Q18 55 30 31C37 16 54 28 73 67L47 109Z','#FFD2A2','none')+p('M73 67Q67 51 59 42','none',n,5))
 const cheeks='M45 103Q40 112 38 124C-2 150 34 205 128 205S258 150 218 124Q209 86 183 67'
 const crown='M97 55Q128 43 159 55'
 const blaze='M110 51Q128 47 146 51C135 83 140 142 169 135Q206 119 232 153C229 185 191 205 128 205S27 185 24 153Q50 119 87 135C116 142 121 83 110 51Z'
 const skull=p(cheeks+'L159 55Q128 43 97 55L66 67Z',gold,'none')+p(blaze,c,'none')+p(cheeks+' '+crown,'none')+p('M75 46L82 61L74 68','none',n,5)
 const eye=(cx)=>{const b=cut(blink),ry=12*(1-b)
 return ry>=3 ? el(cx,90+3*b,9-b*1.4,ry):p('M'+(cx-8)+' 94q8 -5 16 0','none',n,6)}
 const eyes=group('eyes','translate('+(lookX*250)+' '+(lookY*250+27)+')',eye(93)+eye(163))
 const brows=group('brows','translate('+(lookX*175)+' '+(lookY*180+blink*2+23)+')',p('M82 '+(65-brow)+'q8 -9 19 -6 M155 '+(59+brow*.5)+'q11 -3 19 6','none',n,7))
 const paper=report===null?'':group('report',deg(report,128,151),p('M81 148H163L185 170V210Q185 220 175 220H81Q71 220 71 210V158Q71 148 81 148Z',gold)+p('M162 150V164Q162 171 169 171H183',white,n,6)+p('M92 179H137M92 196H158','none',n,6.5))
 const muzzle=group('muzzle','translate('+(lookX*250)+' '+(lookY*175+21)+')',paper+
 p('M92 141Q95 134 128 130Q161 134 164 141C158 164 128 157 128 142C128 157 98 164 92 141Z',c,'none')+
 p('M128 132V142C128 157 98 164 92 141M128 142C128 157 158 164 164 141','none',n,8)+
 p('M105 117C105 102 151 102 151 117C151 125 137 139 128 139C119 139 105 125 105 117Z',n,'none'))
 return group('head','translate('+x+' '+(y+14)+') rotate('+angle+') scale('+S+') translate(-128 -102)',ears+skull+eyes+brows+muzzle)
}
module.exports={head,p,group,el,cut,ease,pulse,deg,n,c,gold,white}
