from PIL import Image, ImageDraw, ImageFilter
S=2048
img=Image.new('RGBA',(S,S),(0,0,0,0))
# blue gradient rounded square (FluxDown-like blue, own deeper navy->cyan)
grad=Image.new('RGB',(S,S))
px=grad.load()
for y in range(S):
    for x in range(0,S,4):
        t=(x+y)/(2*S)
        r=int(10+20*t); g=int(70+110*t); b=int(210+45*(1-t))
        for dx in range(4):
            if x+dx<S: px[x+dx,y]=(r,g,min(b,255))
mask=Image.new('L',(S,S),0)
md=ImageDraw.Draw(mask)
md.rounded_rectangle([64,64,S-64,S-64],radius=430,fill=255)
img.paste(grad,(0,0),mask)
d=ImageDraw.Draw(img,'RGBA')
# subtle glass highlight
ov=Image.new('RGBA',(S,S),(0,0,0,0)); od=ImageDraw.Draw(ov)
od.rounded_rectangle([64,64,S-64,S//2],radius=430,fill=(255,255,255,26))
img.alpha_composite(ov); d=ImageDraw.Draw(img,'RGBA')
# speed / segment lines left of arrow (dynamic segments identity)
for i,(y,w) in enumerate([(620,360),(830,470),(1040,360)]):
    d.rounded_rectangle([300,y,300+w,y+110],radius=55,fill=(165+i*25,210+i*10,255,255))
# white download arrow (bold, slightly right of center)
cx=1240
d.rounded_rectangle([cx-170,430,cx+170,1080],radius=80,fill=(255,255,255,255))
d.polygon([(cx-430,980),(cx+430,980),(cx,1500)],fill=(255,255,255,255))
# tray
d.rounded_rectangle([430,1620,S-430,1760],radius=70,fill=(255,255,255,255))
d.rounded_rectangle([430,1500,570,1690],radius=60,fill=(255,255,255,255))
d.rounded_rectangle([S-570,1500,S-430,1690],radius=60,fill=(255,255,255,255))
import os
ROOT=os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
img.save(os.path.join(ROOT,'assets/icon.png'))
for name,size in [('mipmap-mdpi',48),('mipmap-hdpi',72),('mipmap-xhdpi',96),('mipmap-xxhdpi',144),('mipmap-xxxhdpi',192)]:
    d=os.path.join(ROOT,'android/app/src/main/res',name);os.makedirs(d,exist_ok=True)
    img.resize((size,size),Image.LANCZOS).save(os.path.join(d,'ic_launcher.png'))
    img.resize((size,size),Image.LANCZOS).save(os.path.join(d,'ic_launcher_round.png'))
img.resize((512,512),Image.LANCZOS).save(os.path.join(ROOT,'assets/icon-512.png'))
# ico multi-size
img.save(os.path.join(ROOT,'assets/icon.ico'),sizes=[(16,16),(24,24),(32,32),(48,48),(64,64),(128,128),(256,256)])
print('ok')
