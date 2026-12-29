// The world outside and the water on the glass, in one fragment shader. No library, no textures.
const FRAG = `precision highp float;
// uO: helmet on 0..1 · uF: breath on the glass · uG: glass switched on · uU: scroll in screens · uX: per-world values
uniform vec2 uR,uM;
uniform float uT,uU,uO,uF,uG;
uniform vec4 uX;
float H(float n){
  return fract(sin(n*127.1)*43758.5453);
}
float H2(vec2 p){
  p=fract(p*vec2(123.34,456.21));
  p+=dot(p,p+45.32);
  return fract(p.x*p.y);
}
float N(vec2 p){
  vec2 i=floor(p),f=fract(p);
  f*=f*(3.-2.*f);
  return mix(mix(H2(i),H2(i+vec2(1,0)),f.x),mix(H2(i+vec2(0,1)),H2(i+1.),f.x),f.y);
}
float F(vec2 p){
  float a=.5,s=0.;
  for(int i=0;i<4;i++){
    s+=a*N(p);
    p=mat2(1.6,1.2,-1.2,1.6)*p+3.1;
    a*=.5;
  }
  return s/.94;
}
// distance to the edge of the visor opening, negative inside
float opn(vec2 p,float as,vec2 k){
  float X=as*.5;
  vec2 hs=vec2(X-.012,.482)*k;
  float r=min(.27,X*.75)*min(k.x,k.y);
  p.y+=.018*k.y*(1.-min(abs(p.x)/hs.x,1.));
  vec2 b=abs(p)-hs+r;
  return length(max(b,0.))+min(max(b.x,b.y),0.)-r;
}
// the inside of the shell: close to your eyes, so it is dark and out of focus
vec3 shell(vec2 uv,float o,vec3 spill){
  float e=max(o,0.);
  vec3 c=vec3(.006,.0065,.0075)+spill*(.16*exp(-e*26.)+.035*exp(-e*6.))*(.75+.5*F(uv*vec2(30.,38.)));
  c+=spill*.10*smoothstep(.012,.0,abs(e-.052))*exp(-e*4.);
  return c;
}
// DK: how far dusk has come, 0..1
const float EY=1.15;
float DK;
vec3 sky(vec3 d){
  float h=max(d.y,0.),az=atan(d.x,d.z);
  vec3 c=mix(vec3(.80,.775,.75),vec3(.42,.485,.555),smoothstep(0.,.55,pow(h,.75)));
  c+=vec3(.24,.17,.09)*exp(-pow((az-.42)*1.5,2.))*exp(-h*5.);
  float cl=F(vec2(az*1.7+uT*.006,h*11.)+2.),c2=F(vec2(az*3.6+uT*.009,h*26.)+9.),cm=cl*.66+c2*.34;
  c=mix(c,vec3(.90,.88,.86),smoothstep(.50,.82,cm)*.45*smoothstep(0.,.10,h));
  c*=1.-.34*smoothstep(.56,.24,cm)*smoothstep(.02,.22,h);
  vec3 k=mix(vec3(.40,.36,.33),vec3(.11,.145,.185),smoothstep(0.,.42,h))*(.62+.75*cm);
  k+=vec3(.62,.30,.10)*exp(-pow((az-.30)*1.15,2.))*exp(-h*9.)*(.6+.6*c2);
  c=mix(c,k,DK*.86);
  // rain falling far away
  float vr=smoothstep(.45,.75,F(vec2(az*2.4+3.,2.)))*exp(-h*4.);
  c=mix(c,c*.80,vr*(.5+.5*N(vec2(az*70.+h*22.,1.))));
  float m1=.018+.050*F(vec2(az*2.2+3.,1.))*F(vec2(az*.8,7.)),m2=.005+.038*F(vec2(az*4.1+13.,4.))*smoothstep(-.1,1.2,abs(az-.15));
  c=mix(c,mix(c*.76,c,.35),smoothstep(.0016,-.0016,h-m1));
  c=mix(c,c*.66,smoothstep(.0014,-.0014,h-m2)*.85);
  return mix(c,mix(vec3(.80,.78,.76),vec3(.50,.36,.25),DK),exp(-h*60.)*.5);
}
// a town far off along the shore, out of focus
vec3 town(vec3 d,float wet){
  float az=atan(d.x,d.z),h=abs(d.y);
  vec3 c=vec3(0.);
  for(int i=0;i<3;i++){
    float k=float(i),s=26.+k*17.,x=az*s+k*3.7,id=floor(x),r=H(id+k*31.);
    float on=step(.56,r)*smoothstep(.75,.25,abs(az-.12));
    float R=.0042+.0042*H(id+7.);
    vec2 v=vec2((fract(x)-.5-(H(id+3.)-.5)*.5)/s,h-.005-.006*H(id+k*5.));
    v.y/=mix(1.,9.,wet);
    c+=(H(id+9.)<.86?vec3(1.,.60,.26):vec3(1.,.90,.74))*smoothstep(R,R*.45,length(v))*on*(.35+.8*H(id+1.));
  }
  return c*mix(1.15,.34,wet)*(.25+.75*DK);
}
vec3 world(vec2 uv){
  float cy=cos(uM.x),sy=sin(uM.x);
  vec3 rd=normalize(vec3(uv.x,uv.y+.075+uM.y,1.4));
  rd=vec3(rd.x*cy+rd.z*sy,rd.y,rd.z*cy-rd.x*sy);
  if(rd.y>-.0006)return sky(rd)+town(rd,0.);
  float t=EY/-rd.y;
  vec2 p=rd.xz*t+vec2(0.,uU*.35);
  float nr=exp(-t*.10);
  vec2 g=vec2(F(p*vec2(3.4,1.8)+uT*.12)-.5,F(p*vec2(3.4,1.8)+7.-uT*.10)-.5)*.022;
  // rings where drops land
  for(int i=0;i<2;i++){
    float s=1.5+float(i)*1.3;
    vec2 q=p*s+float(i)*5.3,id=floor(q),f=fract(q)-.5;
    float r=H2(id),tt=fract(uT*.75+r*9.);
    vec2 o=(vec2(H2(id+floor(uT*.75+r*9.)),H2(id+3.+floor(uT*.75+r*9.)))-.5)*.5;
    f-=o;
    float l=length(f);
    g+=f/max(l,.02)*sin((l-tt*.42)*70.)*smoothstep(.055,.0,abs(l-tt*.42))*(1.-tt)*.11*nr;
  }
  vec3 r=reflect(rd,normalize(vec3(g.x,1.,g.y)));
  r.y=max(r.y,.002);
  r=normalize(r);
  vec3 rf=sky(r)+town(normalize(vec3(rd.x+g.x*.3,-rd.y,rd.z)),1.);
  vec2 v=p*1.15,iv=floor(v),fv=fract(v);
  float d1=9.,d2=9.;
  for(int j=-1;j<2;j++)for(int i=-1;i<2;i++){
    vec2 o=vec2(float(i),float(j)),h=vec2(H2(iv+o),H2(iv+o+17.));
    float d=length(o+h-fv);
    if(d<d1){
      d2=d1;
      d1=d;
    }
    else if(d<d2)d2=d;
  }
  float ridge=smoothstep(.055,.0,d2-d1)*nr*nr*smoothstep(.25,.6,F(p*.6+3.));
  float fr=.58+.42*pow(1.+rd.y,4.);
  vec3 bed=mix(vec3(.55,.56,.575),vec3(.13,.145,.165),DK)*(.86+.26*F(p*2.));
  vec3 c=mix(bed,rf,fr);
  c=mix(c,mix(vec3(.86,.85,.84),vec3(.34,.33,.33),DK),ridge*.5);
  return mix(c,mix(vec3(.79,.77,.75),vec3(.42,.31,.23),DK),1.-exp(-t*.0075));
}
// is there water in this cell? A clearing wave runs out from the middle, then it slowly comes back
float alive(vec2 c,float r,float as){
  float d=length(c*vec2(.9/as,1.)),s=uX.y;
  float keep=mix(.50,1.,smoothstep(.12,.55,d))-uX.z*.12;
  float w=smoothstep(s*1.1-.06,s*1.1+.02,d);
  float back=smoothstep(.8,5.5,s);
  return step(r,keep*max(w,back));
}
// lens-shaped drops. n: position inside the drop (-1..1), m: coverage
void bead(vec2 uv,float s,float sd,float mn,float mx,float as,inout vec2 n,inout float m){
  vec2 g=uv*s+sd*7.3,id=floor(g),f=fract(g)-.5;
  float r=H2(id+sd),r2=H2(id+sd*3.+5.);
  f-=(vec2(r2,H2(id+sd+9.))-.5)*.52;
  float R=mix(mn,mx,r2*r2);
  f+=(vec2(N(uv*s*3.1+sd),N(uv*s*3.1+sd+9.))-.5)*R*.55;
  f.y*=.90;
  float d=length(f)/R;
  float a=alive((id+.5-sd*7.3)/s,fract(r*7.7),as);
  float k=smoothstep(1.,1.-.09-.004*s,d)*a;
  if(k>m){
    n=f/R;
    m=k;
  }
}
void main(){
  vec2 uv=(gl_FragCoord.xy-.5*uR)/uR.y;
  float as=uR.x/uR.y;
  DK=uX.x*.84;
  // the helmet comes down from above
  float e=uO*uO*(3.-2.*uO),cy=(1.-e)*2.15;
  vec2 q=uv-vec2(0.,cy);
  float ed=uv.y-(cy-1.10)-.12*uv.x*uv.x;
  float mv=mix(.075,.016,e);
  float o=opn(q,as,vec2(1.03)),in_=smoothstep(-mv,mv,ed),glass=in_*smoothstep(.02,-.02,o);
  vec2 g=uv*(1.-.05*dot(uv,uv)*glass);
  vec3 c=world(g);
  // rain in the air
  float air=0.;
  for(int i=0;i<3;i++){
    float k=float(i);
    vec2 r=uv*vec2(34.+k*22.,1.3+k*.4);
    r.x+=uv.y*2.6+k*5.;
    float id=floor(r.x);
    r.y+=uT*(3.6+k)+H(id+k)*9.;
    air+=smoothstep(.09,.0,abs(fract(r.x)-.5))*smoothstep(0.,.5,fract(r.y))*smoothstep(1.,.72,fract(r.y))*step(.66,H2(vec2(id,floor(r.y))+k));
  }
  c+=vec3(.80,.83,.86)*air*.060;
  vec3 tint=vec3(.66,.70,.745);
  tint=mix(tint,vec3(.80,.84,.90),uX.x);
  if(glass>.01){
    vec2 w=uv-vec2(0.,cy),n=vec2(0.);
    float m=0.;
    bead(w,5.,1.,.05,.20,as,n,m);
    bead(w,10.,2.,.06,.27,as,n,m);
    bead(w,21.,3.,.08,.30,as,n,m);
    bead(w,44.,4.,.08,.30,as,n,m);
    // runners: a heavy drop slides down and leaves a wet track
    for(int i=0;i<2;i++){
      float k=float(i),s=5.5+k*3.1,X=w.x*s+k*4.3,col=floor(X),r=H(col+k*17.),sp=.030+.05*r;
      float y=w.y*.62+uT*sp+.018*sin(uT*1.9+r*30.)+r*7.,cy2=floor(y),fy=fract(y),r2=H2(vec2(col,cy2)+k*9.);
      if(r2>.50)continue;
      float px=(H(r2*91.)-.5)*.6+.10*sin(w.y*13.+r2*40.)*.6;
      vec2 d=vec2((fract(X)-.5-px)/s,(fy-.22)/.62);
      float R=.017+.011*r;
      float a=alive(vec2((col+.5-k*4.3)/s,w.y),r2,as);
      vec2 h=vec2(d.x,d.y*(d.y>0.?.62:1.))/R;
      float l=smoothstep(1.,.88,length(h))*a;
      float tr=smoothstep(R*.62,R*.45,abs(d.x))*step(0.,d.y)*smoothstep(.62,.05,d.y)*a;
      if(tr>.01&&l<.01){
        m*=1.-tr*.85;
        c=mix(c,world(g+vec2(d.x*7.,.02)),tr*.55);
      }
      if(l>m){
        n=h;
        m=l;
      }
    }
    if(m>.01){
      float l=length(n);
      vec3 k=world(vec2(w.x*.55,-.055)-n*vec2(.52,.46)*(1.+.7*l*l));
      k*=1.12-.62*smoothstep(.62,1.,l);
      k+=vec3(1.,.98,.95)*smoothstep(.30,.10,length((n-vec2(-.34,.42))*vec2(1.,1.5)))*.42;
      c=mix(c,k,m*.96);
    }
  }
  c=mix(c,pow(c,vec3(1.16))*tint,glass*uG);
  float s=uX.y;
  c+=vec3(.55,.62,.68)*smoothstep(.05,.0,abs(length(uv*vec2(.9/as,1.))-s*1.1))*smoothstep(.9,.0,s)*.16*glass*uG;
  float br=uF*smoothstep(.35,-.5,uv.y+.16*(F(uv*3.)-.5))*glass;
  c=mix(c,mix(vec3(.66,.67,.68),vec3(.36,.36,.36),DK),br*.75);
  vec3 sp=mix(vec3(.60,.60,.61),vec3(.34,.27,.22),DK);
  c=mix(c,shell(q,max(o,0.),sp),in_*smoothstep(-mv*.9,mv*.9,o));
  c+=(H2(gl_FragCoord.xy+fract(uT)*91.)-.5)*.024;
  gl_FragColor=vec4(pow(max(c,0.),vec3(1.03)),1);
}
`;
function makeScene(cv, frag) {
  const names = ["uM", "uT", "uU", "uO", "uF", "uG", "uX"],
    gl = cv.getContext("webgl", { antialias: false, powerPreference: "high-performance" });
  if (!gl) return null;
  const sh = (t, s) => {
    const o = gl.createShader(t);
    gl.shaderSource(o, s);
    gl.compileShader(o);
    if (!gl.getShaderParameter(o, gl.COMPILE_STATUS)) console.error(gl.getShaderInfoLog(o));
    return o;
  };
  const p = gl.createProgram();
  gl.attachShader(p, sh(gl.VERTEX_SHADER, "attribute vec2 a;void main(){gl_Position=vec4(a,0,1);}"));
  gl.attachShader(p, sh(gl.FRAGMENT_SHADER, frag));
  gl.linkProgram(p);
  if (!gl.getProgramParameter(p, gl.LINK_STATUS)) {
    cv.style.display = "none";
    return null;
  }
  gl.useProgram(p);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  const a = gl.getAttribLocation(p, "a");
  gl.enableVertexAttribArray(a);
  gl.vertexAttribPointer(a, 2, gl.FLOAT, false, 0, 0);
  const U = {};
  for (const n of ["uR", ...names]) U[n] = gl.getUniformLocation(p, n);
  return {
    q: 0.9,
    draw(v) {
      const d = Math.min(devicePixelRatio || 1, 1.6) * this.q,
        w = Math.round(cv.clientWidth * d),
        h = Math.round(cv.clientHeight * d);
      if (cv.width !== w || cv.height !== h) {
        cv.width = w;
        cv.height = h;
        gl.viewport(0, 0, w, h);
      }
      gl.uniform2f(U.uR, w, h);
      for (const n of names) gl["uniform" + v[n].length + "fv"](U[n], v[n]);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    },
  };
}
