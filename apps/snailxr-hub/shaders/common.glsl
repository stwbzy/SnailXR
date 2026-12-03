#version 300 es
// What the liquids of both designs share: the colors of the look, the room behind and the studio
// they reflect. `gpu.rs` puts it before `liquid.frag` (Rocío) and `pool.frag` (Perla).
//
// Coordinates are design units of the window, y down; `uPx` is physical pixels per unit.
precision highp float;
out vec4 outColor;
uniform vec2 uRes; uniform float uPx; uniform float uT;
uniform vec3 uBody[3]; uniform vec3 uRim[3]; uniform vec3 uSsw[3]; uniform vec3 uSky[3];
uniform vec3 uLit[3]; uniform vec3 uKey;
uniform vec4 uW;      // shell, clouds, bubbles, window light
uniform vec4 uM;      // iridescence, glass, glare, coat
uniform float uAmb; uniform float uExp;
const vec3 AMBER[3] = vec3[3](vec3(1.0,0.80,0.44), vec3(0.91,0.52,0.08), vec3(0.45,0.19,0.015));
float hash(vec2 p){ p=fract(p*vec2(123.34,456.21)); p+=dot(p,p+45.32); return fract(p.x*p.y); }
float noise(vec2 p){ vec2 i=floor(p), f=fract(p); f=f*f*(3.-2.*f);
  return mix(mix(hash(i),hash(i+vec2(1,0)),f.x),mix(hash(i+vec2(0,1)),hash(i+vec2(1,1)),f.x),f.y); }
float fbm(vec2 p){ float a=.5,s=0.; for(int i=0;i<4;i++){ s+=a*noise(p);
p=mat2(1.6,1.2,-1.2,1.6)*p+7.3; a*=.5; } return s; }
vec3 ramp(vec3 c[3], float t){ t=clamp(t,0.,1.)*2.;
return t<1.?mix(c[0],c[1],t):mix(c[1],c[2],t-1.); }
vec3 cyc(vec3 c[3], float t){ t=fract(t)*3.;
return t<1.?mix(c[0],c[1],smoothstep(0.,1.,t)):t<2.?mix(c[1],c[2],smoothstep(0.,1.,t-1.)):mix(c[2],c[0],smoothstep(0.,1.,t-2.));
}
float lum(vec3 c){ return dot(c,vec3(.2126,.7152,.0722)); }
vec3 toSrgb(vec3 c){ c=max(c,0.);
return mix(c*12.92, 1.055*pow(c,vec3(1./2.4))-.055, step(.0031308,c)); }
vec3 finish(vec3 c, vec2 fc){ c*=uExp; c=max(mix(vec3(lum(c)),c,1.09),0.); vec3 x=max(c-.80,0.);
c=min(c,vec3(.80))+.20*(1.-exp(-x/.26)); return toSrgb(c)+(hash(fc+fract(uT)*61.)-.5)/255.*1.6; }
/* The room behind everything: uv 0..1, y down. */
vec3 room(vec2 uv, float asp){
  vec2 q=vec2((uv.x-.5)*asp, uv.y-.5);
  vec3 c=ramp(uSky, smoothstep(-.05,1.05,uv.y));
  float a=exp(-dot(q-vec2(-.62,.42),q-vec2(-.62,.42))*2.6), b=exp(-dot(q-vec2(.72,-.42),q-vec2(.72,-.42))*2.2), d=exp(-dot(q-vec2(.5,.66),q-vec2(.5,.66))*3.2);
  float dark=uW.x;
  c=mix(c, c+uLit[0]*.42*a+uLit[1]*.5*b+uLit[2]*.42*d, dark);
  c=mix(c, mix(c,uLit[0],.5*b)+uLit[1]*.16*d, (1.-dark)*.9);
  if(uW.x>.01){ /* growth lines of a shell, seen from inside */
    vec2 s=q-vec2(1.05,-.9); float r=length(s), an=atan(s.y,s.x);
    float wv=r*15.+fbm(vec2(an*3.,r*2.5))*2.6+uT*.02; float ln=.5+.5*sin(wv*2.3);
    c+=uW.x*cyc(uRim, wv*.12+an*.4)*(.010+.026*pow(ln,3.))*smoothstep(.15,1.,r)*(.4+.9*b+.5*d);
  }
  if(uW.y>.01){ /* clouds and a green horizon */
    float n=fbm(vec2(uv.x*asp*1.7-uT*.008, uv.y*3.4+uT*.002));
    float m=smoothstep(.46,.82,n+.16*(1.-abs(uv.y-.45)*1.7));
    c=mix(c, vec3(1.), uW.y*m*.72*(1.-smoothstep(.2,1.05,uv.y)));
    c=mix(c, vec3(.46,.80,.30), uW.y*.5*smoothstep(.86,1.16,uv.y+.05*sin(uv.x*4.+1.)));
  }
  if(uW.w>.01){ /* window light falling across the wall */
    vec2 g=vec2(q.x*.9+q.y*.45, q.y); g.x+=.22; vec2 cell=abs(fract(g*vec2(2.3,1.9)+.5)-.5);
    float pane=(1.-smoothstep(.40,.47,cell.x))*(1.-smoothstep(.41,.47,cell.y));
    float spot=1.-smoothstep(.1,.9,length(q-vec2(-.2,-.18)));
    c+=uW.w*uKey*.20*pane*spot;
  }
  return c;
}
/* The studio the liquid reflects: r with y up, z towards the viewer. */
vec3 studio(vec3 r, float soft){
  float up=r.y*.5+.5;
  vec3 c=mix(uSky[2]*.55+uBody[1]*.12, uSky[1]*.75+uLit[0]*.2, smoothstep(.2,.62,up));
  c=mix(c, uSky[0]+uKey*.10*uAmb, smoothstep(.55,1.,up));
  vec3 kd=normalize(vec3(-.52,.70,.50)); vec3 kx=normalize(cross(vec3(0,1,0),kd)), ky=cross(kd,kx);
  float kz=dot(r,kd);
  vec2 k=vec2(dot(r,kx),dot(r,ky))/max(kz,.02); float e=.05+soft*.5;
  vec2 kq=abs(k)-vec2(.36,.25); float kd2=length(max(kq,0.))+min(max(kq.x,kq.y),0.)-.10;
  float key=kz>0.?(1.-smoothstep(-e*.6,e,kd2))*(.62+.55*smoothstep(-.4,.4,k.y)):0.;
  key*=mix(1., smoothstep(.012,.03,abs(k.x+.02))*smoothstep(.012,.03,abs(k.y)), uW.y*(1.-soft));
  float strip=(1.-smoothstep(.02,.10+e,abs(r.x-.80)))*(1.-smoothstep(.1,.75,abs(r.y-.1)))*smoothstep(-.35,.25,r.z+.3);
  c+=uKey*key*(3.6+3.2*uM.z)+uKey*strip*.75*uM.z+cyc(uRim,r.x*.35+r.y*.3+.1)*.10*smoothstep(-.2,.6,r.y);
  return c;
}
