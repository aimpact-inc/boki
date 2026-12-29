# /// script
# dependencies = ["resvg-py", "pillow"]
# ///
from pathlib import Path
from io import BytesIO
from math import sin, pi
from PIL import Image
from resvg_py import svg_to_bytes

root = Path(__file__).parent
ink, honey, milk, peach = '#301307', '#FFA12D', '#FFF5DE', '#FFB798'
states = ['listening', 'clarify', 'done', 'retry']

def path(d, fill='none', stroke=0):
    return f'<path d="{d}" fill="{fill}" stroke="{ink}" stroke-width="{stroke}"/>'

ear = path('M14 68C3 56 2 9 16 9Q30 7 48 40Z',honey,5)
ear += path('M15 56Q7 16 18 16Q27 16 39 37Z',peach)
folded = path('M40 39C19 25 0 57 5 72Q12 88 26 73Q33 64 40 39',honey,5)
flip = 'translate(120 0) scale(-1 1)'
face = path('M10 82C10 51 32 32 60 32S110 51 110 82Q110 111 60 111T10 82Z',honey,5)
face += path('M12.6 79C20 73 37 96 54 69Q51 47 52 35Q60 34 68 35Q69 47 66 69C83 96 100 73 107.4 79V82Q107.4 108.5 60 108.5T12.6 82Z',milk)

def avatar(state, pulse=0, blink=False):
    tilt = 10 if state=='clarify' else 0
    if blink or state in ('done','retry'):
        eye = 'M34 71H46' if blink else ('M31 72Q39 57 47 72' if state=='done' else 'M36 69Q44 76 49 65')
        eyes = path(eye,'none',5)
    else:
        eyes = f'<ellipse cx="40" cy="70" rx="6" ry="8.5" fill="{ink}"/><circle cx="39" cy="67" r="2" fill="white"/>'
    portrait = face + f'<g id="eyes">{eyes}<g transform="{flip}">{eyes}</g></g>'
    portrait += path('M54 84C54 79 66 79 66 84Q60 94 54 84',ink)
    smile = path('M46 91Q51 101 60 90Q69 101 74 91','none',4)
    mouth = {'listening':smile,'clarify':'<circle cx="60" cy="97" r="4.5" fill="#FF6669" stroke="#301307" stroke-width="3"/>','done':path('M51 95Q60 90 69 95C68 109 52 109 51 95','#FF6669',3.5)+smile,'retry':path('M54 99Q60 91 66 99','none',4)}[state]
    def side(right):
        down = state=='retry' or (right and state=='clarify')
        return f'<g id="ear-{int(right)}" transform="{flip if right else ""} rotate({-10*pulse} 35 48)">{folded if down else ""}</g>' if down else ''
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 120 120" stroke-linecap="round" stroke-linejoin="round">
<g transform="translate(0 {3 if tilt else -4*pulse}) rotate({tilt} 60 65)">
<g id="ears">{''.join(f'<g transform="{t} rotate({-10*pulse} 35 48)">{ear}</g>' for t in (['',flip] if state in ('listening','done') else [''] if state=='clarify' else []))}</g>
<g id="face">{portrait}<g id="mouth">{mouth}</g></g>
{side(False)}{side(True)}
</g></svg>'''

def render(svg,size):
    return Image.open(BytesIO(svg_to_bytes(svg_string=svg,skip_system_fonts=True,width=size,height=size))).convert('RGBA')

if __name__ == "__main__":
    preview=Image.new('RGB',(640,240),'#FCF7F0')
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
