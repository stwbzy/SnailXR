// The liquid of Rocío: drops, neck, lens and their reflections.
//
// Shapes are 2.5D: a smooth-min distance field (as `snail_ui::GooField`) whose height comes from
// the distance to the edge, lit by a small studio. It is the shader of the approved prototype
// (round 3, "Rocío"); the CPU twin for a PC without OpenGL is `soft.rs`, much simpler.
#define N 30
uniform int uN; uniform vec3 uHas; uniform vec4 uA[N]; uniform vec4 uB[N]; uniform vec4 uC[N];
// A: cx cy rx ry   B: kind(0 ellipse,1 rounded box,2 box with a plate) corner bevel layer   C: axis.x axis.y matter(0 body..1 ssw) state(0 ok, -1 asleep, 1 amber, 2 bubble)
uniform float uK; uniform vec3 uPlate; uniform float uPlateA;
struct F { float d; float bev; vec2 c; float r; float ssw; float sleep; float amber; float ghost;
float plate; };
float sd(int i, vec2 p){
  vec4 a=uA[i], b=uB[i], c=uC[i]; vec2 q=p-a.xy;
  if(b.x<.5){ q=vec2(dot(q,c.xy), dot(q,vec2(-c.y,c.x))); vec2 k=q/a.zw;
  float k0=length(k), k1=length(k/a.zw); return k1<1e-6?-min(a.z,a.w):k0*(k0-1.)/k1; }
  vec2 e=abs(q)-(a.zw-b.y); return length(max(e,0.))+min(max(e.x,e.y),0.)-b.y;
}
float height(vec2 p, float layer, out float d){
  d=1e5; float bev=1.;
  for(int i=0;i<uN;i++){ if(uB[i].w!=layer) continue; float e=sd(i,p);
  float h=clamp(.5+.5*(e-d)/uK,0.,1.); d=mix(e,d,h)-uK*h*(1.-h); bev=mix(uB[i].z,bev,h); }
  float x=1.-clamp(-d/bev,0.,1.); return sqrt(max(1.-x*x,0.))*bev;
}
F field(vec2 p, float layer){
  F f; f.d=1e5; f.bev=1.; f.c=p; f.r=1.; f.ssw=0.; f.sleep=0.; f.amber=0.; f.ghost=0.; f.plate=0.;
  for(int i=0;i<uN;i++){ if(uB[i].w!=layer) continue; float e=sd(i,p);
  float h=clamp(.5+.5*(e-f.d)/uK,0.,1.); f.d=mix(e,f.d,h)-uK*h*(1.-h);
    f.bev=mix(uB[i].z,f.bev,h); f.c=mix(uA[i].xy,f.c,h); f.r=mix(max(uA[i].z,uA[i].w),f.r,h);
    f.ssw=mix(uC[i].z,f.ssw,h); float s=uC[i].w;
    f.sleep=mix(s<0.?-s:0.,f.sleep,h); f.amber=mix(s>.01&&s<1.01?s:0.,f.amber,h);
    f.ghost=mix(s>1.5?1.:0.,f.ghost,h); f.plate=mix(step(1.5,uB[i].x),f.plate,h); }
  return f;
}
vec3 layerOver(vec3 bg, vec2 p, float layer){
  float px=1./uPx; vec2 L=normalize(vec2(-.55,-.83));
  /* shadow, and the light the drop lets through */
  float ds; float dd; height(p-vec2(5.,16.),layer,ds); height(p-vec2(9.,26.),layer,dd);
  float sh=1.-smoothstep(-16.,30.,ds); float dark=uW.x;
  bg*=1.-sh*mix(.26,.60,dark); bg+=ramp(uBody,.25)*mix(.16,.10,dark)*(1.-smoothstep(-34.,2.,dd))*sh;
  F f=field(p,layer); float a=1.-smoothstep(-px*.8,px*.8,f.d); if(a<=0.) return bg;
  float d0; float e=1.2;
  float hx=height(p+vec2(e,0.),layer,d0)-height(p-vec2(e,0.),layer,d0), hy=height(p+vec2(0.,e),layer,d0)-height(p-vec2(0.,e),layer,d0);
  vec3 n=normalize(vec3(-hx,-hy,2.*e*1.12)); vec3 up=vec3(n.x,-n.y,n.z);
  float edge=clamp(1.-n.z,0.,1.); vec2 q=(p-f.c)/max(f.r,1.); float asp=uRes.x/uRes.y;
  /* body */
  float t=.5+.5*dot(q,-L); float flow=fbm(q*1.7+vec2(uT*.03,-uT*.02)+f.c*.01);
  vec3 body=ramp(uBody,t*.92+.08*flow); body=mix(body, ramp(uSsw,t), f.ssw);
  body=mix(body, ramp(AMBER,t*.85+.1), f.amber);
  vec3 refr=room((p-n.xy*38.*(1.-.4*edge))/uRes, asp);
  vec3 tint=mix(mix(vec3(1.), body/max(lum(body),.08)*.8, .7), vec3(1.), f.ghost);
  float glass=uM.y*(1.-f.ssw*.4); vec3 col=mix(body, refr*tint, clamp(glass*.55+f.ghost*.9,0.,1.));
  /* nacre inside */
  float ph=flow*.9+q.x*.35-q.y*.25+n.z*.8; vec3 ir=cyc(uRim,ph);
  float irw=uM.x*(1.-f.sleep)*(1.-f.ssw*.6)*(1.-f.amber);
  col=mix(col, col*.6+ir*mix(.28,.55,1.-uW.x), irw*(.10+.16*smoothstep(.35,.8,flow)));
  /* depth: dark towards the light, the light gathers on the far side */
  float far=clamp(dot(n.xy,-L),0.,1.), near=clamp(dot(n.xy,L),0.,1.);
  col*=1.-.42*near*smoothstep(0.,.8,edge)*(1.-f.ghost);
  vec3 glow=mix(mix(uRim[0],uBody[0],.35), uSsw[0], f.ssw); glow=mix(glow,AMBER[0],f.amber);
  col+=glow*pow(far,1.5)*smoothstep(.02,.55,edge)*mix(.62,.42,uW.x)*(1.-.85*f.sleep)*(1.-.7*f.ghost);
  /* plate */
  float inside=smoothstep(f.bev*.80,f.bev*.80+1.6,-f.d)*f.plate;
  vec3 plate=mix(room(p/uRes,asp),uPlate,uPlateA);
  plate+=uKey*.020*(1.-smoothstep(-.6,.7,dot(q,-L)*1.2))*uPlateA;
  /* coat */
  float fr=.035+.965*pow(clamp(1.-n.z,0.,1.),3.6); vec3 r=reflect(vec3(0,0,-1),up);
  vec3 env=studio(r,.02);
  float rimw=pow(edge,1.5)*uM.w*(1.-.75*f.sleep);
  vec3 rim=cyc(uRim, .18+.42*dot(normalize(n.xy+1e-4),vec2(.7,.7))+.22*flow+.25*n.z);
  col=mix(col, rim, clamp(rimw*.80,0.,.92)); col=mix(col, env, clamp(fr*.62,0.,1.)*(1.-.6*f.sleep));
  col+=env*.07*uM.z*(1.-.7*f.sleep);
  vec3 g=vec3(lum(col)); col=mix(col, mix(g,uSky[1],.35)*mix(.8,.62,uW.x), f.sleep*.72);
  col=mix(col, plate, inside);
  float lip=f.plate*(1.-smoothstep(.4,2.6,abs(-f.d-f.bev*.80)));
  col=mix(col, rim*mix(.75,1.,1.-uW.x), lip*.55);
  return mix(bg,col,a);
}
void main(){
  vec2 p=vec2(gl_FragCoord.x, uRes.y*uPx-gl_FragCoord.y)/uPx; float asp=uRes.x/uRes.y;
  vec3 c=room(p/uRes,asp);
  if(uW.z>.01){ for(int i=0;i<9;i++){ float k=float(i); float r=10.+34.*hash(vec2(k,3.));
  vec2 b=vec2(hash(vec2(k,1.))*uRes.x, mod(hash(vec2(k,2.))*(uRes.y+200.)-uT*(5.+6.*hash(vec2(k,5.))),uRes.y+200.)-100.);
      b.x+=14.*sin(uT*.3+k*2.); vec2 q=(p-b)/r; float l=length(q);
      float bz=uW.z*mix(.30,1.,smoothstep(.18,.40,abs(b.x/uRes.x-.5)));
      if(l<1.){ float z=sqrt(1.-l*l); float fr=pow(1.-z,2.2);
      c=mix(c, cyc(uRim,z*1.4+q.x*.4+k*.2)*1.05, fr*.62*bz);
      c+=vec3(1.)*bz*(.75*(1.-smoothstep(.10,.17,length((q-vec2(-.42,-.5))*vec2(1.,1.5))))+.2*(1.-smoothstep(.05,.12,length(q-vec2(.45,.5)))));
      } } }
  for(int l=0;l<3;l++) if(uHas[l]>.5) c=layerOver(c,p,float(l));
  outColor=vec4(finish(c,gl_FragCoord.xy),1.);
}
