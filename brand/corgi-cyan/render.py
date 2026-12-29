# /// script
# dependencies = ["resvg-py", "pillow"]
# ///
from pathlib import Path
from io import BytesIO
from math import sin, pi
from PIL import Image
from resvg_py import svg_to_bytes

root = Path(__file__).parent
ink, blue, milk, aqua = '#071737', '#5874A4', '#FFF9EC', '#54F5ED'
states = ['listening', 'clarify', 'done', 'retry']

def path(d, fill='none', stroke=0):
    return f'<path d="{d}" fill="{fill}" stroke="{ink}" stroke-width="{stroke}"/>'

def avatar(state, pulse=0, blink=False):
    tilt = 10 if state=='clarify' else 0
    ear = path('M14 68C3 56 2 9 16 9Q30 7 48 40Z',blue,5)
    ear += path('M15 56Q7 16 18 16Q27 16 39 37Z',aqua)
    folded = path('M40 39C19 25 0 57 5 72Q12 88 26 73Q33 64 40 39',blue,5)
    flip = 'translate(120 0) scale(-1 1)'
    face = path('M10 82C10 51 32 32 60 32S110 51 110 82Q110 111 60 111T10 82Z',blue,5)
    face += path('M12.5 79Q19 78 29 83L91 83Q101 78 107.5 79V82Q107.5 108.5 60 108.5T12.5 82Z',milk)
    face += path('M51 35Q52 33 69 35Q68 66 60 66T51 35',milk)
    face += path('M20 76C20 60 43 40 54 58Q60 68 66 58C77 40 100 60 100 76C100 87 87 92 73 82Q60 73 47 82C33 92 20 87 20 76',ink)
    eye = {'listening':'M40 64V75','clarify':'M40 62V73','done':'M31 72Q39 57 47 72','retry':'M31 71Q40 76 47 66'}[state]
    if blink: eye='M34 71H46'
    eyes = f'<path d="{eye}" fill="none" stroke="{aqua}" stroke-width="{7 if blink or state in ("done","retry") else 10}"/>'
    face += f'<g id="eyes">{eyes}<g transform="{flip}">{eyes}</g></g>'
    face += path('M54 84C54 79 66 79 66 84Q60 94 54 84',ink)
    smile = path('M46 91Q51 101 60 90Q69 101 74 91','none',4)
    mouth = {'listening':smile,'clarify':'<circle cx="60" cy="97" r="4.5" fill="#FF816B" stroke="#071737" stroke-width="3"/>','done':path('M51 95Q60 90 69 95C68 109 52 109 51 95','#FF816B',3.5)+smile,'retry':path('M54 99Q60 91 66 99','none',4)}[state]
    def side(right):
        down = state=='retry' or (right and state=='clarify')
        return f'<g id="ear-{int(right)}" transform="{flip if right else ""} rotate({-10*pulse} 35 48)">{folded if down else ""}</g>' if down else ''
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 120 120" stroke-linecap="round" stroke-linejoin="round">
<g transform="translate(0 {3 if tilt else -4*pulse}) rotate({tilt} 60 65)">
<g id="ears">{''.join(f'<g transform="{t} rotate({-10*pulse} 35 48)">{ear}</g>' for t in (['',flip] if state in ('listening','done') else [''] if state=='clarify' else []))}</g>
<g id="face">{face}<g id="mouth">{mouth}</g></g>
{side(False)}{side(True)}
</g></svg>'''

def render(svg,size):
    return Image.open(BytesIO(svg_to_bytes(svg_string=svg,skip_system_fonts=True,width=size,height=size))).convert('RGBA')

preview=Image.new('RGB',(640,240),'#F2F6FB')
for i,state in enumerate(states):
    svg=avatar(state)
    (root/f'{state}.svg').write_text(svg)
    for y,size in [(12,128),(155,32),(201,24)]:
        im=render(svg,size)
        if size==128: im.save(root/f'{state}.png')
        preview.paste(im,(80+160*i-size//2,y),im)
preview.save(root/'sizes.png')
frames=[]
for i in range(48):
    im=render(avatar('listening' if i<16 else 'done',sin(pi*(i-16)/12) if 16<=i<=28 else 0,i in (12,13)),192)
    bg=Image.new('RGB',im.size,'white')
    bg.paste(im,mask=im)
    frames.append(bg)
frames[0].save(root/'feedback.gif',save_all=True,append_images=frames[1:],duration=50,loop=0)
