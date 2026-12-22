#!/usr/bin/env python3
"""Test clip for bench.py: a winter night with snow, pines and small coloured
lights, both eyes side by side at 3200x1792, raw RGB24 (17 MB a frame).

  python3 tools/video_quality/scene.py <out.rgb> <frames> <step>

<step> is the scene time between frames: 1 for a game at 72 fps, 2.4 for 30 fps.
The camera pans until it runs out of background, at frames * step = 133.
"""
import sys

import numpy as np

if len(sys.argv) != 4:
    raise SystemExit(__doc__)
W,H,N=1600,1792,int(sys.argv[2]); step=float(sys.argv[3])
if N*step>133:
    raise SystemExit("the clip is too long: frames * step must stay under 133")
rng=np.random.default_rng(7)
PW=2600
yy=np.linspace(0,1,H,dtype=np.float32)[:,None]
bg=np.zeros((H,PW,3),np.float32)
bg[...,0]=12+18*yy; bg[...,1]=16+22*yy; bg[...,2]=34+30*yy
bg[int(H*.72):]=np.array([150,160,185],np.float32)*0.55+rng.normal(0,5,(H-int(H*.72),PW,1))
xs=np.arange(PW)[None,:]; ys=np.arange(H)[:,None]
for i in range(16):   # pinos con textura fina
    cx=rng.integers(0,PW); base=int(H*rng.uniform(.70,.92)); h=int(rng.uniform(500,1100)); 
    t=(ys-(base-h))/h; m=(t>0)&(t<1)&(np.abs(xs-cx)<t*h*.32*(0.75+0.25*np.sin(t*40)))
    tex=rng.normal(0,14,(H,PW)).astype(np.float32)
    g=np.array([18,62,30],np.float32)*rng.uniform(.6,1.2)
    for c in range(3): bg[...,c]=np.where(m,np.clip(g[c]+tex*(.5 if c!=1 else 1),0,255),bg[...,c])
    n=140; ty=rng.uniform(.05,1,n); lx=(cx+rng.uniform(-1,1,n)*ty*h*.28).astype(int); ly=(base-h+ty*h).astype(int)
    cols=np.array([[255,20,20],[20,255,40],[30,60,255],[255,190,20],[255,30,220],[20,230,255]],np.float32)
    for x,y in zip(lx,ly):
        r=int(rng.integers(1,4)); c=cols[rng.integers(6)]
        if 12<x<PW-12 and 12<y<H-12:
            d=np.hypot(*np.mgrid[-10:11,-10:11]); a=np.clip(r+.5-d,0,1)+.35*np.exp(-(d/5)**2); a=np.clip(a,0,1)[...,None]
            bg[y-10:y+11,x-10:x+11]=bg[y-10:y+11,x-10:x+11]*(1-a)+c*a
nf=6000
fx=rng.uniform(0,PW,nf);fy=rng.uniform(0,H,nf);z=rng.uniform(.25,1,nf);ph=rng.uniform(0,6.28,nf)
out=open(sys.argv[1],'wb')
def eye(f,off):
    t=f*step; pan=60+t*7+off*6
    x0=int(pan); fr=pan-x0
    im=bg[:,x0:x0+W]*(1-fr)+bg[:,x0+1:x0+W+1]*fr
    px=(fx-pan*(.6+z)+off*18*z+12*np.sin(ph+t*.08))%(W+8)-4; py=(fy+t*(4+11*z))%(H+8)-4
    ix=np.floor(px).astype(int); iy=np.floor(py).astype(int); s=.6+2.2*z
    im=np.pad(im,((8,8),(8,8),(0,0)))
    for dy in range(-3,4):
        for dx in range(-3,4):
            a=np.clip(s+.5-np.hypot(ix+dx-px,iy+dy-py),0,1)*(.45+.5*z)
            k=a>0; X=ix[k]+dx+8;Y=iy[k]+dy+8; ok=(X>=0)&(X<W+16)&(Y>=0)&(Y<H+16)
            X,Y,A=X[ok],Y[ok],a[k][ok][:,None]
            im[Y,X]=im[Y,X]*(1-A)+235*A
    return im[8:-8,8:-8]
for f in range(N):
    out.write(np.clip(np.concatenate([eye(f,0),eye(f,1)],1)+.5,0,255).astype(np.uint8).tobytes())
