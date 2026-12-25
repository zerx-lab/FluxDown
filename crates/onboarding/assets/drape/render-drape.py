"""离线渲染欢迎页主视觉「垂幕」：几片大于画面的幕面自右上落下，一束光沿幕面向下走。

用法：pip install moderngl numpy pillow && python render-drape.py [--preview]
输出 drape-{dark,light}-{0..7}.webp。几何不动，只有光的位置不同：0 号几乎无光，1..7 从高处走到低处。
运行时只叠化相邻两张图，不做实时 3D。
"""
import sys
from pathlib import Path

import moderngl
from PIL import Image

PREVIEW = "--preview" in sys.argv
W, H = (1280, 800) if PREVIEW else (2400, 1500)
FRAMES, SCALE = 8, 2
OUT = Path(__file__).parent

VS = "#version 410\nout vec2 uv; void main(){ vec2 p=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2)); uv=p; gl_Position=vec4(p*2.-1.,0.,1.); }"
FS = """#version 410
in vec2 uv; out vec4 o; uniform float uAspect,uPaper,uLit; uniform vec2 uLamp;
const int N=4;
// 每条边线是一段二次曲线：顶部、控制点、底部的横坐标。疏密刻意不均，标题落在 0、1 之间最大的一片上
const vec3 E[6]=vec3[6](vec3(-.62,-1.05,-2.35),vec3(1.06,1.56,-1.34),vec3(1.26,2.16,.10),vec3(2.45,1.86,1.30),vec3(3.4,3.1,2.9),vec3(5.,5.,5.));
float hash(vec2 p){ return fract(sin(dot(p,vec2(12.9898,78.233)))*43758.5453); }
float edge(int i,float y){ float t=(1.1-y)/2.2,u=1.-t; vec3 e=E[i]; return u*u*e.x+2.*t*u*e.y+t*t*e.z; }
float width(int i,float y){ return edge(i+1,y)-edge(i,y); }
// 幕面起伏：边缘卷起，随后缓缓沉入下一片之下
float relief(int i,vec2 p){
  float b=max(width(i,p.y),.10),w=(p.x-edge(i,p.y))/b,s=.95*(1.-exp(-b/.95));
  return s*(.60*exp(-w*b/s*2.6)+.07*sin(w*3.2+p.y*.9+float(i)*1.9)*smoothstep(0.,.4,w)); }
void main(){
  vec2 p=(uv*2.-1.)*vec2(uAspect,1.); int s=-1; for(int i=0;i<N;i++) if(p.x>edge(i,p.y)) s=i;
  const float e=.0015; float i_=float(s);
  vec2 g=vec2(relief(s,p+vec2(e,0.))-relief(s,p-vec2(e,0.)),relief(s,p+vec2(0.,e))-relief(s,p-vec2(0.,e)))/(2.*e);
  if(s<0) g=vec2(.16,.05)*(p.x+1.1);
  vec3 n=normalize(vec3(-g*1.15,1.)),V=vec3(0.,0.,1.);
  float slope=(edge(max(s,0),p.y+e)-edge(max(s,0),p.y-e))/(2.*e),k=1./sqrt(1.+slope*slope);
  float in_=(p.x-edge(s,p.y))*k,out_=(edge(s+1,p.y)-p.x)*k; if(s<0) in_=9.; if(s>=N-1) out_=9.;

  float calm=s==0?.34:1.; // 标题所在的一片少受光，保证可读
  vec3 d=vec3(uLamp-p,.55); float r2=dot(d,d); vec3 L=normalize(d),h=normalize(L+V);
  float near=exp(-dot(d.xy,d.xy)*1.05),x=max(dot(n,L)*.85+.15,0.),sheen=pow(max(dot(n,h),0.),14.),gloss=pow(max(dot(n,h),0.),90.);
  float shade=1.-.86*exp(-out_*5.2)-.10*exp(-out_*26.); // 上层幕面投下的软影
  float up=.5+.5*dot(n,normalize(vec3(-.5,.7,.5)));

  // 暗版：石墨底，光经过处才带一点蓝
  vec3 ink=mix(vec3(.0010,.0013,.0024),vec3(.0062,.0078,.0132),up*up),steel=vec3(.060,.095,.190),silver=vec3(.60,.66,.78);
  vec3 dark=ink*(.35+.65*shade); dark+=uLit*shade*calm*(steel*x*near*.95+mix(steel,silver,.55)*sheen*near*.55+silver*gloss*near*.16);
  dark+=uLit*shade*vec3(.022,.085,.42)*exp(-in_*3.8)*near*mix(.55,.95,calm); // 薄边透光的晕染
  // 亮版：同一几何，瓷白底，影子偏蓝灰
  vec3 low=vec3(.50,.565,.69),mid=vec3(.80,.835,.895),high=vec3(.985,.980,.968); // 高光偏暖，影子偏冷
  float t=clamp((.36+.62*up)*(.30+.70*shade)+uLit*near*(.30*x+.34*sheen)*shade*mix(.6,1.,calm),0.,1.);
  vec3 light=t<.5?mix(low,mid,smoothstep(0.,.5,t)):mix(mid,high,smoothstep(.5,.92,t));
  light=mix(light,light*vec3(.70,.84,1.10),.40*uLit*exp(-in_*4.2)*near);

  // 发丝亮边：只在有光的一段出现
  float px=2.6/1500.,line=smoothstep(px*2.2,px*.5,abs(in_-px*1.2)),lit=pow(near,1.6)*uLit;
  dark+=vec3(.62,.72,.90)*line*(lit*1.1+.010); light=mix(light,vec3(1.),line*(.25+.65*lit));
  vec3 c=mix(1.-exp(-dark*1.9),light,uPaper); c=mix(pow(c,vec3(1./2.2)),c,uPaper);
  o=vec4(c+(hash(gl_FragCoord.xy)-.5)*mix(2.6,1.6,uPaper)/255.,1.); }"""

ctx = moderngl.create_standalone_context(require=410)
prog = ctx.program(vertex_shader=VS, fragment_shader=FS)
vao = ctx.vertex_array(prog, [])


def render(paper, frame):
    """frame 0 几乎无光；1..FRAMES-1 灯从右上走到左下。"""
    fbo = ctx.simple_framebuffer((W * SCALE, H * SCALE))
    fbo.use()
    t = max(0, frame - 1) / (FRAMES - 2)
    prog["uAspect"].value = W / H
    prog["uPaper"].value = float(paper)
    prog["uLit"].value = .10 if frame == 0 else 1.
    # 灯贴着 1 号边线走：从右上滑到标题下方，再到左下
    y = 1.02 - 1.98 * t
    q = (1.1 - y) / 2.2
    prog["uLamp"].value = ((1 - q) ** 2 * 1.06 + 2 * q * (1 - q) * 1.56 - q * q * 1.34 + .22, y)
    vao.render(moderngl.TRIANGLES, 3)
    image = Image.frombytes("RGB", (W * SCALE, H * SCALE), fbo.read()).transpose(Image.FLIP_TOP_BOTTOM)
    return image.resize((W, H), Image.BOX)


if __name__ == "__main__":
    for name, paper in (("dark", 0), ("light", 1)):
        for frame in (0, 2, 4, 6) if PREVIEW else range(FRAMES):
            image = render(paper, frame)
            image.save(f"/tmp/fd-t/{name}-{frame}.png") if PREVIEW else image.save(OUT / f"drape-{name}-{frame}.webp", quality=96, method=6)
