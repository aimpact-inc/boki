# /// script
# dependencies = ["resvg-py", "pillow"]
# ///
from math import sin, cos, pi, tau
from PIL import Image, ImageDraw, ImageFont
from render import root, path, ink, honey, milk, face, ear, folded, flip, render

pink, gold = '#FF6067', '#FFB020'
names = ['listen','think','clarify','wave','done','retry','run','love','nap']
labels = ['在听','思考中','确认一下','嗨！','完成啦','再试一次','出发！','喜欢你','打个盹']
duration = 3600
count = 72

def g(content, x=0, y=0, angle=0, sx=1, sy=None):
    return f'<g transform="translate({x} {y}) rotate({angle}) scale({sx} {sx if sy is None else sy})">{content}</g>'

def oval(x,y,w,h,fill=ink,line=0):
    return f'<ellipse cx="{x}" cy="{y}" rx="{w}" ry="{h}" fill="{fill}" stroke="{ink}" stroke-width="{line}"/>'

def smooth(x):
    x = max(0,min(1,x))
    return x*x*(3-2*x)

def hold(t,a,b,c,d):
    return smooth((t-a)/(b-a))*smooth((d-t)/(d-c))

def bell(t,c,w):
    return smooth(1-abs(t-c)/w)

def stroke(d,color,width):
    return f'<path d="{d}" fill="none" stroke="{color}" stroke-width="{width}"/>'

def star(x,y,s):
    return g(path('M0 -12Q2 -2 10 0Q2 2 0 12Q-2 2 -10 0Q-2 -2 0 -12',gold),x,y,0,s)

def heart(x,y,s,r=0):
    return g(path('M0 15C-33 -7 -9 -23 0 -10C10 -23 32 -7 0 15',pink)+stroke('M-10 -5Q-9 -9 -6 -9','#FFB8AE',2.4),x,y,r,s)

def paw(x,y,s=1,r=0,pads=False):
    p=oval(0,0,13,12,milk,4.5)
    if pads:
        p+=oval(0,3,5,4,'#F78A79')
        for i in (-1,0,1):
            p+=oval(i*5,-5+abs(i)*2,2,2.4,'#F78A79')
    return g(p,x,y,r,s)

def head(x,y,s=1,r=0,ears=(0,0),mood='smile',blink=0,look=(0,0),blush=0,flop=(False,False),squash=0,wink=0):
    rear,front='',''
    for i,a in enumerate(ears):
        if flop[i]:
            piece=g(g(folded,-38,-39),38,39,a)
            front+=f'<g transform="{flip if i else ""}">{piece}</g>'
        else:
            piece=g(g(ear,-35,-48),35,48,a)
            rear+=f'<g transform="{flip if i else ""}">{piece}</g>'
    features=''
    for i,ex in enumerate([40,80]):
        close=max(blink,wink if i else 0)
        if mood in ('grin','happy'):
            eye=path('M-8 2Q0 -10 8 2','none',4.7)
        elif mood in ('sad','sleep'):
            eye=path('M-7 0Q0 7 7 -1','none',4)
            if mood=='sad':
                ex+=3 if not i else -3
                eye=g(eye,0,0,24 if i else -24)
        elif close>.86:
            eye=path('M-6 1Q0 3 6 1','none',4)
        else:
            eye=g(oval(0,0,6,8.5)+oval(-1.4,-3,2,2,'white'),look[0],look[1],0,1,1-.83*close)
        features+=g(eye,ex,70)
        if blush:
            features+=oval(27+i*66,83,7*blush,3.4*blush,'#FFA48B')
    features+=path('M54 84C54 79 66 79 66 84Q60 94 54 84',ink)
    smile=path('M46 91Q51 101 60 90Q69 101 74 91','none',4)
    if mood in ('grin','pant'):
        features+=path('M51 95Q60 90 69 95C68 109 52 109 51 95',pink,3.5)+smile
    elif mood=='sad':
        features+=path('M54 99Q60 91 66 99','none',4)
    elif mood=='oh':
        features+=oval(60,97,4.3,4.8,pink,3)
    elif mood=='think':
        features+=path('M55 96Q59 98 64 95','none',3.5)
    else:
        features+=smile
    return g(g(rear+face+features+front,-60,-60),x,y,r,s*(1+squash*.5),s*(1-squash))

def tail(x,y,a):
    return g(path('M-7 1C-9 -11 -5 -24 6 -25Q19 -8 7 3Z',honey,4)+path('M-4 -15Q-2 -21 5 -22Q8 -17 8 -11Z',milk),x,y,a)

def draw(name,t):
    u=t*tau
    breath=sin(u)
    blink=bell(t,.34,.033)+bell(t,.79,.03)
    if name=='listen':
        a=bell(t,.19,.07)-.42*bell(t,.26,.05)
        b=bell(t,.61,.075)-.36*bell(t,.68,.055)
        return head(80,82+2*breath,.98,3*(b-a),(-4+17*a,-4+18*b),blink=blink,look=(3*(b-a),-2*(a+b)),squash=.017*breath)
    if name=='think':
        glance=hold(t,.12,.23,.47,.57)-hold(t,.6,.72,.88,.99)
        art=head(77,88+2*breath,.88,-6+4*glance,(-9,-13+4*breath),'think',blink,(4*glance,-4))
        art+=paw(68+3*glance,130+2*breath,.95,10)
        for i in range(3):
            k=(2*t-i*.15)%1
            h=bell(k,.32,.31)
            art+=oval(61+15*i,22-6*h,3.2+1.8*h,3.2+1.8*h,ink if h<.3 else gold)
        return art
    if name=='clarify':
        k=hold(t,.07,.22,.69,.88)
        roll=16*k+4*bell(t,.21,.055)-3*bell(t,.29,.06)
        art=head(73,86,.91,roll,(-2+8*k,7*sin(u*3)*k),'oh' if k>.35 else 'smile',bell(t,.82,.035),flop=(False,True))
        q=stroke('M-9 -8C-7 -23 16 -16 8 -4C5 0 0 0 0 6','#EB7907',6)+oval(0,16,3.6,3.6,'#EB7907')
        return art+g(q,128,39-4*k,8,k+.15*bell(t,.24,.07))
    if name=='wave':
        k=hold(t,.03,.18,.72,.9)
        w=sin(4*tau*(t-.18))*k
        art=head(74,83-3*k,.9,-7*k+2*w,(4*w,-5*w),'pant' if k>.3 else 'smile',bell(t,.93,.03),blush=k,wink=hold(t,.28,.32,.5,.54))
        art+=paw(105+16*k+10*w,126-33*k+2*abs(w),1.15,28*w,True)
        return art+star(136,54,.8*bell(t,.32,.1))+star(22,68,.64*bell(t,.56,.12))
    if name=='done':
        k=max(0,min(1,(t-.15)/.32))
        h=4*k*(1-k)
        land=bell(t,.49,.06)+bell(t,.12,.055)
        lift=hold(t,.13,.23,.44,.54)
        y=112-30*h+4*land
        art=tail(111,y-3,48+27*sin(7*u))
        for side in (-1,1):
            art+=oval(80+side*(18+5*h),y+20,10,8,milk,4)
        art+=oval(80,y,35,25,honey,4)+oval(80,y+3,25,19,milk)
        art+=head(80,y-36,.78,-5*h,(-14*h, -14*h),'grin' if .17<t<.77 else 'smile',bell(t,.1,.04),blush=h,squash=.1*land)
        for side in (-1,1):
            art+=paw(80+side*(26+12*lift),y+6-23*lift,.85)
        for j,(x,y0) in enumerate([(17,62),(133,35),(139,91),(24,18),(26,113)]):
            v=hold(t,.17+j*.023,.28+j*.023,.39+j*.023,.64+j*.023)
            art+=star(x,y0+12*(t-.35),v*(.75+.24*(j%2)))
        return art
    if name=='retry':
        k=hold(t,.05,.24,.54,.73)
        drop=hold(t,.24,.33,.49,.57)
        art=head(77,72+16*k,.93,4*k-6*bell(t,.77,.08),(-6*k,-6*k),'sad' if k>.32 else 'smile',bell(t,.65,.05),flop=(True,True),squash=.045*k)
        return art+g(path('M0 -12Q-15 6 0 8Q15 6 0 -12','#73BEDE')+oval(-2,2,1.5,2,'white'),131,47+43*smooth((t-.25)/.36),9,drop)+star(125,48,.8*bell(t,.8,.1))
    if name=='run':
        phase=4*u
        y=103+4*cos(phase*2)
        art=tail(125,y-7,33+19*sin(phase))
        for side in [-1,1]:
            for j,x in enumerate([69,113]):
                offset=side*(1 if j else -1)
                art+=g(oval(0,10,8,14,milk,4),x,y+10+offset*4*sin(phase),offset*48*cos(phase))
            if side==-1:
                art+=oval(93,y,44,23,honey,4)+oval(92,y+10,36,11,milk)
        art+=head(56,y-23,.73,-8+3*sin(phase*2),(6*sin(phase),-13+6*sin(phase)),'pant',blink,(-2,0))
        for i in range(2):
            p=(t*4+.5*i)%1
            art+=oval(121+30*p,128+7*i,7*sin(p*pi),2*sin(p*pi),'#E6B87C')
        return art
    if name=='love':
        k=hold(t,.06,.22,.79,.94)
        beat=bell(t,.32,.062)+bell(t,.46,.062)+bell(t,.69,.07)
        art=head(80,69+2*breath,.84,-6*k,(4*beat,4*beat),'happy' if k>.3 else 'smile',blink,blush=k)
        art+=heart(80,130-7*k,1.24+.22*k+.15*beat)
        for i in (-1,1):
            art+=paw(80+i*(25-6*k),130-5*k,.78)
        for i,(x,c) in enumerate([(23,.23),(134,.46),(28,.64)]):
            art+=heart(x,88-43*((t-c)/.25),.54*bell(t,c+.11,.13),12*(-1)**i)
        return art
    if name=='nap':
        art=tail(129,108,32+14*bell(t,.63,.08))
        art+=oval(102,106+2*breath,40,24+2*breath,honey,4)
        art+=oval(124,122,12,8,milk,4)
        art+=head(58,91+2*breath,.8,4,(-20+2*breath,-15+7*bell(t,.62,.07)),'sleep',squash=.025*breath)
        art+=paw(37,130,.78)+paw(88,130,.78)
        for i in range(2):
            v=(t+i*.5)%1
            art+=g(stroke('M-6 -6H6L-6 6H6',ink,3.4),116+22*v,74-49*v,10*sin(v*tau),(.6+.6*v)*hold(v,0,.16,.8,1))
        return art

def frame(name,i,size=256):
    content=draw(name,i/count)
    svg=f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 160" stroke-linecap="round" stroke-linejoin="round">{content}</svg>'
    return render(svg,size)

# Start each loop on a readable pose, including in still previews.
start = [13,20,18,26,22,29,0,33,10]

def encode(images, dest, transparent):
    sample=Image.new('RGB',(128*6,128*4),'#FFF9F2')
    for i,frame0 in enumerate(images[::3]):
        sm=frame0.resize((128,128))
        sample.paste(sm,((i%6)*128,(i//6)*128),sm if transparent else None)
    swatches=[ink,honey,milk,pink,gold,'#FFB798','#FFFAF3','#73BEDE','#FFB8AE','#F78A79','#FFA48B','#EB7907','#683B22','#E6B87C','#FFFFFF']
    n=127-len(swatches)
    colors=sample.quantize(n,method=Image.Quantize.MEDIANCUT,dither=Image.Dither.NONE).getpalette()[:3*n]
    for swatch in swatches:
        colors.extend(bytes.fromhex(swatch[1:]))
    palette=Image.new('P',(1,1))
    palette.putpalette(colors)
    frames=[]
    for im in images:
        p=im.convert('RGB').quantize(palette=palette,dither=Image.Dither.NONE)
        if transparent:
            p.putpalette(colors+[0,0,0])
            p.paste(127,mask=im.getchannel('A').point(lambda x:255 if x<128 else 0))
        frames.append(p)
    options=dict(transparency=127,background=127,disposal=2) if transparent else dict(disposal=1)
    frames[0].save(dest,save_all=True,append_images=frames[1:],duration=duration//count,loop=0,optimize=False,**options)
    with Image.open(dest) as check:
        assert check.info['loop']==0
        ms=0
        for i in range(check.n_frames):
            check.seek(i)
            ms+=check.info['duration']
            if transparent:
                assert check.convert('RGBA').getchannel('A').getbbox()==images[ms//50-1].getchannel('A').point(lambda v:255 if v>=128 else 0).getbbox()
        assert ms==duration

if __name__=='__main__':
    out=root/'motions'
    out.mkdir(exist_ok=True)
    font=ImageFont.truetype('/System/Library/Fonts/Hiragino Sans GB.ttc',18,index=1)
    grid=Image.new('RGB',(660,660),'#FFFAF3')
    pen=ImageDraw.Draw(grid)
    for i,label in enumerate(labels):
        pen.text((110+220*(i%3),193+220*(i//3)),label,fill='#683B22',font=font,anchor='mm')
    previews=[grid.copy() for _ in range(count)]
    for j,name in enumerate(names):
        images=[]
        margin=256
        for i in range(count):
            im=frame(name,(i+start[j])%count,512).resize((256,256),Image.Resampling.LANCZOS)
            x,y,r,b=im.getchannel('A').point(lambda v:255 if v>=128 else 0).getbbox()
            margin=min(margin,x,y,256-r,256-b)
            images.append(im)
            sm=im.resize((174,174),Image.Resampling.LANCZOS)
            previews[i].paste(sm,(23+220*(j%3),6+220*(j//3)),sm)
        print(name,margin,flush=True)
        assert margin>=2
        encode(images,out/f'{j+1:02}-{name}.gif',True)
    previews[0].save('/tmp/honey-first.png')
    encode(previews,out/'preview.gif',False)
