// The liquid of Perla: drops over a still mirror of the same liquid.
//
// Balls joined by smooth minimums and marched by rays, with the shader of the approved prototype
// (round 3, "Perla"). Added here: the edges of the drops and of their reflections are covered in
// part instead of all or nothing, because the window draws one ray per pixel. Without OpenGL,
// `scene::Pool::flat` gives `soft.rs` the same drops in two dimensions.
//
// World: x to the right, y up from the water, z towards the viewer; the big drop has radius 1.
#define N 8
uniform int uN; uniform vec4 uS[N]; uniform vec4 uQ[N];   // S: xyz radius   Q: squash ssw sleep -
uniform float uK, uKG;                                      // how drops melt together, and with the water
uniform vec4 uRing[4];                                      // x z age strength
uniform vec4 uCam;                                          // screen centre xy (units), units per world unit, tilt
uniform vec4 uGhost;                                        // a clear bubble: xyz radius
uniform float uSleep;
struct M { float d; float w; float ssw; float sleep; };
float water(vec2 x){ float h=0.;
  for(int i=0;i<4;i++){ vec4 g=uRing[i]; if(g.w<=0.) continue; float r=length(x-g.xy), f=g.z*1.55;
    float d=(r-f)*1.5; float e=exp(-d*d)*exp(-g.z*.75)*g.w; h+=.055*e*cos((r-f)*9.); }
  return h+.0035*sin(x.x*2.1+uT*.7)*sin(x.y*1.7-uT*.5); }
M map(vec3 p){
  M m; m.d=1e5; m.w=1.; m.ssw=0.; m.sleep=0.;
  for(int i=0;i<uN;i++){ vec4 s=uS[i], q=uQ[i]; vec3 v=p-s.xyz; v.y/=q.x; v.xz*=sqrt(q.x);
    float e=(length(v)-s.w)*min(q.x,1./sqrt(q.x));
    float h=clamp(.5+.5*(e-m.d)/uK,0.,1.); m.d=mix(e,m.d,h)-uK*h*(1.-h);
    m.ssw=mix(q.y,m.ssw,h); m.sleep=mix(q.z,m.sleep,h); }
  float g=p.y-water(p.xz); float h=clamp(.5+.5*(g-m.d)/uKG,0.,1.);
  m.d=mix(g,m.d,h)-uKG*h*(1.-h); m.w=h; return m;
}
vec3 nor(vec3 p){ vec2 e=vec2(.0022,0.);
  return normalize(vec3(map(p+e.xyy).d-map(p-e.xyy).d, map(p+e.yxy).d-map(p-e.yxy).d, map(p+e.yyx).d-map(p-e.yyx).d)); }
float occl(vec3 p, vec3 n){ float o=0., s=1.;
  for(int i=1;i<5;i++){ float h=.07*float(i)*float(i); o+=(h-map(p+n*h).d)*s; s*=.62; }
  return clamp(1.-1.15*o,0.,1.); }
float shade(vec3 p, vec3 l){ float r=1., t=.05;
  for(int i=0;i<18;i++){ float d=map(p+l*t).d; r=min(r,7.*d/t); t+=clamp(d,.04,.35); if(r<.01||t>5.) break; }
  return clamp(r,0.,1.); }
vec3 backdrop(vec3 rd){
  vec2 uv=vec2(.5+rd.x*mix(.62,1.35,uW.y), .44-rd.y*mix(1.25,1.75,uW.y)); return room(uv,uRes.x/uRes.y); }
const vec3 KEY=vec3(-.52,.70,.50);
vec3 drop(vec3 p, vec3 n, vec3 v, M m, float ao){
  vec3 L=normalize(KEY); float nv=clamp(dot(n,v),0.,1.); float lit=.5+.5*dot(n,normalize(vec3(-.45,.78,.42)));
  float pole=smoothstep(.72,.94,n.y);                       // where the angle means nothing
  float flow=fbm(n.xz*2.2+vec2(4.1,uT*.02));
  if(pole<.999&&dot(n.xz,n.xz)>1e-8){
    float ang=fbm(vec2(atan(n.z,n.x)*1.1+n.y*1.4, n.y*2.1+uT*.02)*1.25);
    flow=mix(ang, flow, pole);
  }
  vec3 body=ramp(uBody,1.02-lit*1.02+.12*(flow-.5)); body=mix(body,ramp(uSsw,1.-lit),m.ssw);
  float dif=clamp(dot(n,L)*.62+.38,0.,1.); dif*=dif*.35+.65; vec3 col=body*(.26+.22*uAmb+.86*dif);
  vec3 dark=ramp(uBody,1.);
  col=mix(col,col*dark/max(lum(dark),.12)*.62,(1.-uW.x)*.75*(1.-smoothstep(.0,.42,lit))*(1.-m.ssw));
  /* light that went through and gathers low on the far side */
  float thru=pow(clamp(dot(n,normalize(vec3(.55,-.62,.35)))*.5+.5,0.,1.),3.2);
  vec3 gl=mix(mix(uRim[0],uBody[0],.45),uSsw[0],m.ssw); col+=gl*thru*mix(.50,.62,uM.y)*(1.-.8*m.sleep);
  float ring=(1.-smoothstep(.10,.62,nv))*(1.-uW.x)*(1.-.6*m.ssw)*(1.-m.sleep);
  col=mix(col, col*dark/max(max(dark.r,dark.g),dark.b), ring*.80);
  /* clear liquid bends the room */
  vec3 thr=room(vec2(.56-n.x*.62,.50+n.y*.60),uRes.x/uRes.y);
  col=mix(col, thr*mix(vec3(1.),body/max(lum(body),.1)*.72,.45)*1.10, uM.y*.82*(1.-m.sleep)*(1.-.8*m.ssw));
  /* nacre */
  float ph=1.05*nv+.55*flow+.28*n.y+.15*n.x; vec3 ir=cyc(uRim,ph); ir=mix(ir, pow(ir,vec3(1.9))*1.35, uW.x);
  float irw=uM.x*(1.-m.sleep)*(1.-.55*m.ssw);
  col=mix(col, col*mix(.45,.30,uW.x)+ir*(.30+.50*dif)*mix(1.25,1.10,uW.x), irw*(.15+.26*smoothstep(.35,.75,flow)+.52*pow(1.-nv,1.5)));
  float fr=.04+.96*pow(1.-nv,4.6); vec3 r=reflect(-v,n);
  vec3 e=r.y<-.02?mix(uBody[1]*.35+uSky[2]*.25, backdrop(vec3(r.x,-r.y*.4,r.z)), .5):studio(r,.0);
  col=mix(col, e, clamp(fr*.85,0.,1.)*(1.-.55*m.sleep)); col+=studio(r,.02)*.085*uM.z*(1.-.7*m.sleep);
  vec3 g=vec3(lum(col)); col=mix(col, g*mix(vec3(1.),uSky[1]*1.4,.4)*mix(.82,.55,uW.x), m.sleep*.75);
  return col*mix(.55,1.,ao);
}
vec3 bubble(vec3 c, vec3 ro, vec3 rd, float pix){
  if(uGhost.w<.01) return c; vec3 q=ro-uGhost.xyz; float b=dot(q,rd), far=max(dot(q,q)-b*b,0.), k=uGhost.w*uGhost.w-far;
  if(k<0.) return c;
  vec3 n=(q+rd*(-b-sqrt(k)))/uGhost.w; float nv=clamp(dot(n,-rd),0.,1.); float f=pow(1.-nv,2.6);
  vec3 o=mix(c, cyc(uRim,nv*1.3+n.y*.4)*mix(1.05,.8,uW.x), f*.80);
  o+=studio(reflect(rd,n),.02)*.10+studio(reflect(rd,-n*vec3(1,-1,1)),.05)*.03;
  return mix(c,o,clamp((uGhost.w-sqrt(far))/(pix*-b),0.,1.)); }
/* The surface of the water at p, seen along rd. */
vec3 surface(vec3 p, vec3 n, vec3 rd, vec3 far, float ao, vec3 bc, float br){
  vec3 L=normalize(KEY); vec3 v=-rd; vec3 r=reflect(rd,n); r.y=abs(r.y);
  float nv=clamp(dot(n,v),0.,1.); float fr=.05+.95*pow(1.-nv,3.4);
  vec3 ref=backdrop(r); ref=mix(ref, studio(r,.35), .12*uM.z);
  /* the drop, seen upside down in the liquid */
  vec3 o2=p-bc; float b2=dot(o2,r), k2=b2*b2-dot(o2,o2)+br*br;
  if(k2>0.&&(b2<0.||dot(o2,o2)<br*br)){ float q=.04, edge=1., eq=0.; bool rh=false; M rm;
    for(int i=0;i<34;i++){ vec3 x=p+r*q; rm=map(x); if(rm.d<.006&&rm.w>.4){ rh=true; break; }
      float near=rm.d/(.010+.004*q); if(rm.w>.4&&near<edge){ edge=near; eq=q; }
      q+=max(rm.d,.02)*.95; if(q>7.) break; }
    float c=rh?1.:1.-edge; if(!rh) q=eq;
    if(c>0.){ vec3 x=p+r*q; if(!rh) rm=map(x); ref=mix(ref, drop(x,nor(x),-r,rm,1.), .92*c); } }
  vec3 deep=mix(ramp(uBody,.62), uSky[1], mix(.35,.62,uW.x))*mix(.92,.48,uW.x);
  deep=mix(deep, vec3(lum(deep))*mix(1.,.8,uW.x), uSleep*.6);
  float reach=length(p.xz); float sh=reach<9.?shade(p+vec3(0,.02,0),L):1.;
  vec3 cw=mix(deep*(.62+.38*sh), ref, clamp(fr*1.15+.18,0.,.94)); cw*=mix(.62,1.,ao);
  /* light focused through the drop onto the liquid */
  for(int i=0;i<uN;i++){ vec4 S=uS[i]; if(S.w<.05) continue; vec2 cc=S.xz-L.xz/L.y*S.y*.82;
    float dd=length((p.xz-cc)*vec2(1.,1.25))/(S.w*.95);
    cw+=mix(mix(uRim[0],uBody[0],.4),uSsw[0],uQ[i].y)*exp(-dd*dd*3.2)*mix(.30,.18,uW.x)*(1.-uQ[i].z)*smoothstep(0.,.6,S.y-S.w*.4); }
  return mix(cw, far, smoothstep(5.5,17.,length(p.xz-vec2(0.,1.))));
}
void main(){
  vec2 px=vec2(gl_FragCoord.x, uRes.y*uPx-gl_FragCoord.y)/uPx; vec2 s=vec2(px.x-uCam.x, uCam.y-px.y)/uCam.z;
  vec3 ta=vec3(0.,1.15,0.); vec3 fw=normalize(vec3(0.,-uCam.w,-1.)); vec3 ro=ta-fw*9.;
  vec3 uu=vec3(1,0,0), vv=cross(uu,fw); vec3 rd=normalize(fw*9.+uu*s.x+vv*s.y);
  float pix=1./(9.*uPx*uCam.z);                             // width of a pixel at distance 1
  float tp=rd.y<-.0005?ro.y/-rd.y:1e4; vec3 far=backdrop(rd); vec3 col=far;
  /* bound of everything that stands on the water */
  vec3 bc=vec3(0.,1.15,0.); float br=3.1; vec3 oc=ro-bc; float bb=dot(oc,rd), bk=bb*bb-dot(oc,oc)+br*br;
  bool hit=false; float t=0., edge=1., et=0.; M m;
  if(bk>0.&&-bb-sqrt(bk)<tp){ t=max(-bb-sqrt(bk),0.); float te=min(-bb+sqrt(bk),tp+1.);
    for(int i=0;i<90;i++){ m=map(ro+rd*t); float near=m.d/(pix*t)-.45; if(near<0.){ hit=true; break; }
      if(m.w>.6&&near<edge){ edge=near; et=t; }
      t+=m.d*.82; if(t>te) break; } }
  if(!hit&&tp<200.){ t=tp; m=map(ro+rd*t); hit=true; m.w=0.; }
  if(hit){
    vec3 p=ro+rd*t; vec3 v=-rd; vec3 n=m.w>.001||length(p.xz)<4.5?nor(p):vec3(0,1,0);
    float ao=length(p.xz)<4.5?occl(p,n):1.; float w=smoothstep(.03,.45,m.w);
    vec3 cw=w<1.?surface(p,n,rd,far,ao,bc,br):vec3(0.);
    col=w>0.?mix(cw,drop(p,n,v,m,ao),w):cw;
    if(w>.5) edge=1.;
  }
  if(edge<1.){ vec3 p=ro+rd*et; vec3 n=nor(p); M e=map(p); col=mix(col, drop(p,n,-rd,e,occl(p,n)), 1.-edge); }
  col=bubble(col,ro,rd,pix);
  outColor=vec4(finish(col,gl_FragCoord.xy),1.);
}
