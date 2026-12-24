//! Built-in default wallpapers (Windows 10 / 11 hero wallpapers + `frame-rust` MIT Open Catalog),
//! procedural 32-bit BMP rendering, pack installation, and `frame-rust` launcher/settings bridge.
use std::{
    f32::consts::TAU,
    fs,
    path::{Path, PathBuf},
};

/// One built-in static or interactive live wallpaper definition.
pub struct DefaultWallpaperSpec {
    pub id: &'static str,
    pub title_ru: &'static str,
    pub title_en: &'static str,
    pub title_tr: &'static str,
    pub is_live: bool,
    pub project_json: &'static str,
    pub index_html: &'static str,
    pub preview_svg: &'static str,
}

/// Complete built-in pack: 2 OS signature static wallpapers + 6 `frame-rust` MIT Open Catalog scenes.
pub const ALL_SPECS: &[DefaultWallpaperSpec] = &[
    DefaultWallpaperSpec {
        id: "win10-hero",
        title_ru: "Windows 10 Стандартные (тёмно-синие)",
        title_en: "Windows 10 Hero Dark",
        title_tr: "Windows 10 Varsayılan (Koyu Mavi)",
        is_live: false,
        project_json: "",
        index_html: "",
        preview_svg: "",
    },
    DefaultWallpaperSpec {
        id: "win11-bloom",
        title_ru: "Windows 11 Стандартные (тёмный Bloom)",
        title_en: "Windows 11 Bloom Dark",
        title_tr: "Windows 11 Varsayılan (Koyu Bloom)",
        is_live: false,
        project_json: "",
        index_html: "",
        preview_svg: "",
    },
    DefaultWallpaperSpec {
        id: "aurora-borealis",
        title_ru: "Северное сияние (Aurora)",
        title_en: "Northern Lights Aurora",
        title_tr: "Kuzey Işıkları (Aurora)",
        is_live: true,
        project_json: r##"{
  "title": "Northern Lights Aurora",
  "type": "web",
  "file": "index.html",
  "preview": "preview.svg",
  "tags": ["Nature", "Relaxing", "Landscape"],
  "general": {
    "properties": {
      "schemecolor": { "order": 0, "text": "Primary Aurora Color", "type": "color", "value": "0.1 0.95 0.65" },
      "secondarycolor": { "order": 1, "text": "Secondary Aurora Color", "type": "color", "value": "0.52 0.32 0.96" },
      "speed": { "order": 2, "text": "Wave Speed", "type": "slider", "min": 0.2, "max": 3.0, "step": 0.1, "value": 1.0 },
      "stars": { "order": 3, "text": "Star Density", "type": "slider", "min": 20, "max": 260, "step": 10, "value": 120 }
    }
  }
}"##,
        index_html: r##"<!doctype html><html><head><meta charset="utf-8"><style>html,body,canvas{margin:0;width:100%;height:100%;overflow:hidden;background:#040914;display:block}</style></head><body><canvas id="c"></canvas><script>
const c=document.getElementById("c"),ctx=c.getContext("2d");
let W=0,H=0,paused=false,t=0,last=performance.now();
let cfg={c1:[26,242,166],c2:[133,82,245],speed:1,stars:120};
let starList=[];
function parseCol(s){const p=String(s).split(" ").map(Number);return p.length>=3?p.slice(0,3).map(v=>Math.round(Math.max(0,Math.min(1,v))*255)):[26,242,166];}
function rebuildStars(){starList=Array.from({length:cfg.stars},()=>({x:Math.random(),y:Math.random()*0.72,r:0.6+Math.random()*1.7,p:Math.random()*6.28}));}
function resize(){W=c.width=innerWidth;H=c.height=innerHeight;}
addEventListener("resize",resize);resize();rebuildStars();
window.wallpaperPropertyListener={
  applyUserProperties(p){
    if(p.schemecolor)cfg.c1=parseCol(p.schemecolor.value);
    if(p.secondarycolor)cfg.c2=parseCol(p.secondarycolor.value);
    if(p.speed)cfg.speed=Number(p.speed.value)||1;
    if(p.stars){cfg.stars=Math.max(20,Math.min(300,Number(p.stars.value)||120));rebuildStars();}
  },
  setPaused(v){paused=!!v;if(!paused)last=performance.now();}
};
function draw(now){
  requestAnimationFrame(draw);
  if(paused)return;
  const dt=Math.min(0.05,(now-last)/1000);last=now;t+=dt*cfg.speed;
  const bg=ctx.createLinearGradient(0,0,0,H);
  bg.addColorStop(0,"#030814");bg.addColorStop(0.65,"#09172b");bg.addColorStop(1,"#040912");
  ctx.fillStyle=bg;ctx.fillRect(0,0,W,H);
  for(const s of starList){
    const a=0.35+0.65*(0.5+0.5*Math.sin(t*1.6+s.p));
    ctx.fillStyle=`rgba(230,242,255,${a.toFixed(2)})`;
    ctx.beginPath();ctx.arc(s.x*W,s.y*H,s.r,0,6.283);ctx.fill();
  }
  ctx.save();ctx.globalCompositeOperation="lighter";
  for(let b=0;b<4;b++){
    const phase=t*0.35+b*1.4;
    const baseY=H*(0.24+b*0.09);
    const col=b%2===0?cfg.c1:cfg.c2;
    const g=ctx.createLinearGradient(0,baseY-H*0.22,0,baseY+H*0.26);
    g.addColorStop(0,`rgba(${col[0]},${col[1]},${col[2]},0)`);
    g.addColorStop(0.45,`rgba(${col[0]},${col[1]},${col[2]},0.22)`);
    g.addColorStop(1,`rgba(${col[0]},${col[1]},${col[2]},0)`);
    ctx.fillStyle=g;ctx.beginPath();ctx.moveTo(0,H);
    for(let x=0;x<=W+40;x+=40){
      const nx=x/W;
      const y=baseY+Math.sin(nx*5.2+phase)*H*0.07+Math.cos(nx*9.1-phase*1.3)*H*0.035;
      ctx.lineTo(x,y);
    }
    ctx.lineTo(W,H);ctx.closePath();ctx.fill();
  }
  ctx.restore();
  ctx.fillStyle="#030710";ctx.beginPath();ctx.moveTo(0,H);
  ctx.lineTo(0,H*0.86);ctx.lineTo(W*0.18,H*0.76);ctx.lineTo(W*0.35,H*0.84);
  ctx.lineTo(W*0.58,H*0.73);ctx.lineTo(W*0.78,H*0.82);ctx.lineTo(W,H*0.77);ctx.lineTo(W,H);ctx.fill();
}
requestAnimationFrame(draw);
</script></body></html>"##,
        preview_svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#050b18"/><stop offset="1" stop-color="#0b1d33"/></linearGradient><linearGradient id="a1" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#19f5a8" stop-opacity=".85"/><stop offset=".5" stop-color="#38bdf8" stop-opacity=".6"/><stop offset="1" stop-color="#a855f7" stop-opacity="0"/></linearGradient><filter id="b"><feGaussianBlur stdDeviation="18"/></filter></defs><rect width="640" height="360" fill="url(#bg)"/><path d="M-20 220 Q160 60 330 170 T660 95 L660 270 Q460 200 280 250 T-20 290 Z" fill="url(#a1)" filter="url(#b)"/><circle cx="110" cy="64" r="1.8" fill="#fff" opacity=".8"/><circle cx="290" cy="42" r="1.4" fill="#fff" opacity=".7"/><circle cx="480" cy="70" r="2" fill="#fff" opacity=".9"/><circle cx="560" cy="120" r="1.3" fill="#fff" opacity=".6"/><path d="M0 320 L130 270 L250 305 L410 255 L560 298 L640 275 L640 360 L0 360 Z" fill="#040812"/></svg>"##,
    },
    DefaultWallpaperSpec {
        id: "orbital-constellation",
        title_ru: "Созвездия (Constellation)",
        title_en: "Constellation Mesh",
        title_tr: "Takımyıldız Ağı (Constellation)",
        is_live: true,
        project_json: r##"{
  "title": "Constellation Mesh",
  "type": "web",
  "file": "index.html",
  "preview": "preview.svg",
  "tags": ["Technology", "Abstract", "Sci-Fi"],
  "general": {
    "properties": {
      "schemecolor": { "order": 0, "text": "Node & Line Color", "type": "color", "value": "0.22 0.74 0.97" },
      "nodes": { "order": 1, "text": "Node Count", "type": "slider", "min": 25, "max": 120, "step": 5, "value": 65 },
      "speed": { "order": 2, "text": "Motion Speed", "type": "slider", "min": 0.2, "max": 2.5, "step": 0.1, "value": 0.9 }
    }
  }
}"##,
        index_html: r##"<!doctype html><html><head><meta charset="utf-8"><style>html,body,canvas{margin:0;width:100%;height:100%;overflow:hidden;background:#080c15;display:block}</style></head><body><canvas id="c"></canvas><script>
const c=document.getElementById("c"),ctx=c.getContext("2d");
let W=0,H=0,paused=false,mx=-999,my=-999,last=performance.now();
let cfg={col:[56,189,248],nodes:65,speed:0.9},pts=[];
function parseCol(s){const p=String(s).split(" ").map(Number);return p.length>=3?p.slice(0,3).map(v=>Math.round(Math.max(0,Math.min(1,v))*255)):[56,189,248];}
function rebuild(){pts=Array.from({length:cfg.nodes},()=>({x:Math.random()*W,y:Math.random()*H,vx:(Math.random()-0.5)*34,vy:(Math.random()-0.5)*34,r:1.6+Math.random()*2.2}));}
function resize(){W=c.width=innerWidth;H=c.height=innerHeight;if(!pts.length)rebuild();}
addEventListener("resize",resize);addEventListener("mousemove",e=>{mx=e.clientX;my=e.clientY;});
resize();
window.wallpaperPropertyListener={
  applyUserProperties(p){
    if(p.schemecolor)cfg.col=parseCol(p.schemecolor.value);
    if(p.nodes){cfg.nodes=Math.max(20,Math.min(130,Number(p.nodes.value)||65));rebuild();}
    if(p.speed)cfg.speed=Number(p.speed.value)||0.9;
  },
  setPaused(v){paused=!!v;if(!paused)last=performance.now();}
};
function draw(now){
  requestAnimationFrame(draw);
  if(paused)return;
  const dt=Math.min(0.05,(now-last)/1000);last=now;
  ctx.fillStyle="#080c15";ctx.fillRect(0,0,W,H);
  const maxD=Math.min(W,H)*0.22;
  for(const p of pts){
    p.x+=p.vx*dt*cfg.speed;p.y+=p.vy*dt*cfg.speed;
    if(p.x<0||p.x>W)p.vx*=-1;if(p.y<0||p.y>H)p.vy*=-1;
  }
  for(let i=0;i<pts.length;i++){
    const a=pts[i];
    for(let j=i+1;j<pts.length;j++){
      const b=pts[j],d=Math.hypot(a.x-b.x,a.y-b.y);
      if(d<maxD){
        ctx.strokeStyle=`rgba(${cfg.col[0]},${cfg.col[1]},${cfg.col[2]},${((1-d/maxD)*0.38).toFixed(3)})`;
        ctx.lineWidth=1;ctx.beginPath();ctx.moveTo(a.x,a.y);ctx.lineTo(b.x,b.y);ctx.stroke();
      }
    }
    const dm=Math.hypot(a.x-mx,a.y-my);
    if(dm<maxD*1.15){
      ctx.strokeStyle=`rgba(${cfg.col[0]},${cfg.col[1]},${cfg.col[2]},${((1-dm/(maxD*1.15))*0.65).toFixed(3)})`;
      ctx.lineWidth=1.2;ctx.beginPath();ctx.moveTo(a.x,a.y);ctx.lineTo(mx,my);ctx.stroke();
    }
    ctx.fillStyle=`rgba(${cfg.col[0]},${cfg.col[1]},${cfg.col[2]},0.92)`;
    ctx.beginPath();ctx.arc(a.x,a.y,a.r,0,6.283);ctx.fill();
  }
}
requestAnimationFrame(draw);
</script></body></html>"##,
        preview_svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><rect width="640" height="360" fill="#090d16"/><g stroke="#38bdf8" stroke-opacity=".42" stroke-width="1.3"><line x1="120" y1="90" x2="250" y2="140"/><line x1="250" y1="140" x2="360" y2="85"/><line x1="250" y1="140" x2="320" y2="235"/><line x1="360" y1="85" x2="495" y2="160"/><line x1="320" y1="235" x2="495" y2="160"/><line x1="120" y1="90" x2="170" y2="250"/><line x1="170" y1="250" x2="320" y2="235"/></g><g fill="#e0f2fe"><circle cx="120" cy="90" r="4"/><circle cx="250" cy="140" r="5"/><circle cx="360" cy="85" r="3.5"/><circle cx="495" cy="160" r="4.5"/><circle cx="320" cy="235" r="4.5"/><circle cx="170" cy="250" r="3.5"/></g></svg>"##,
    },
    DefaultWallpaperSpec {
        id: "bokeh-drift",
        title_ru: "Золотое боке (Bokeh)",
        title_en: "Golden Bokeh Drift",
        title_tr: "Altın Bokeh Parıltısı",
        is_live: true,
        project_json: r##"{
  "title": "Golden Bokeh Drift",
  "type": "web",
  "file": "index.html",
  "preview": "preview.svg",
  "tags": ["Abstract", "Relaxing"],
  "general": {
    "properties": {
      "schemecolor": { "order": 0, "text": "Primary Bokeh Color", "type": "color", "value": "0.96 0.58 0.08" },
      "accentcolor": { "order": 1, "text": "Accent Bokeh Color", "type": "color", "value": "0.99 0.85 0.32" },
      "count": { "order": 2, "text": "Orb Count", "type": "slider", "min": 15, "max": 90, "step": 5, "value": 42 },
      "speed": { "order": 3, "text": "Drift Speed", "type": "slider", "min": 0.2, "max": 2.5, "step": 0.1, "value": 1.0 }
    }
  }
}"##,
        index_html: r##"<!doctype html><html><head><meta charset="utf-8"><style>html,body,canvas{margin:0;width:100%;height:100%;overflow:hidden;background:#080607;display:block}</style></head><body><canvas id="c"></canvas><script>
const c=document.getElementById("c"),ctx=c.getContext("2d");
let W=0,H=0,paused=false,mx=0.5,my=0.5,last=performance.now();
let cfg={c1:[245,148,20],c2:[252,217,82],count:42,speed:1};
let orbs=[];
function parseCol(s){const p=String(s).split(" ").map(Number);return p.length>=3?p.slice(0,3).map(v=>Math.round(Math.max(0,Math.min(1,v))*255)):[245,148,20];}
function rebuild(){orbs=Array.from({length:cfg.count},()=>{const z=0.2+Math.random()*0.8;return{x:Math.random(),y:Math.random(),z,r:(24+Math.random()*115)*z,vx:(-0.008-Math.random()*0.015)*z,vy:(Math.random()-0.5)*0.006,mix:Math.random(),p:Math.random()*6.28};});}
function resize(){W=c.width=innerWidth;H=c.height=innerHeight;}
addEventListener("resize",resize);addEventListener("mousemove",e=>{mx=e.clientX/Math.max(1,W);my=e.clientY/Math.max(1,H);});
resize();rebuild();
window.wallpaperPropertyListener={
  applyUserProperties(p){
    if(p.schemecolor)cfg.c1=parseCol(p.schemecolor.value);
    if(p.accentcolor)cfg.c2=parseCol(p.accentcolor.value);
    if(p.count){cfg.count=Math.max(10,Math.min(100,Number(p.count.value)||42));rebuild();}
    if(p.speed)cfg.speed=Number(p.speed.value)||1;
  },
  setPaused(v){paused=!!v;if(!paused)last=performance.now();}
};
function draw(now){
  requestAnimationFrame(draw);
  if(paused)return;
  const dt=Math.min(0.05,(now-last)/1000);last=now;
  ctx.fillStyle="#070506";ctx.fillRect(0,0,W,H);
  ctx.save();ctx.globalCompositeOperation="lighter";
  for(const o of orbs){
    o.x+=o.vx*dt*cfg.speed;o.y+=o.vy*dt*cfg.speed;o.p+=dt*0.9;
    if(o.x<-0.15)o.x=1.15;if(o.y<-0.15)o.y=1.15;if(o.y>1.15)o.y=-0.15;
    const px=o.x*W+(mx-0.5)*48*o.z,py=o.y*H+(my-0.5)*36*o.z;
    const r=o.r*(0.92+0.08*Math.sin(o.p));
    const col=[0,1,2].map(i=>Math.round(cfg.c1[i]+(cfg.c2[i]-cfg.c1[i])*o.mix));
    const a=0.14+0.26*(0.5+0.5*Math.sin(o.p*0.7));
    const g=ctx.createRadialGradient(px,py,r*0.15,px,py,r);
    g.addColorStop(0,`rgba(${col[0]},${col[1]},${col[2]},${(a*1.1).toFixed(3)})`);
    g.addColorStop(0.75,`rgba(${col[0]},${col[1]},${col[2]},${(a*0.65).toFixed(3)})`);
    g.addColorStop(1,`rgba(${col[0]},${col[1]},${col[2]},0)`);
    ctx.fillStyle=g;ctx.beginPath();ctx.arc(px,py,r,0,6.283);ctx.fill();
  }
  ctx.restore();
}
requestAnimationFrame(draw);
</script></body></html>"##,
        preview_svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><rect width="640" height="360" fill="#090708"/><g opacity=".78"><circle cx="150" cy="120" r="78" fill="#f59e0b" opacity=".28"/><circle cx="290" cy="230" r="102" fill="#fbbf24" opacity=".24"/><circle cx="465" cy="145" r="88" fill="#f97316" opacity=".32"/><circle cx="520" cy="265" r="64" fill="#fde047" opacity=".35"/><circle cx="215" cy="170" r="34" fill="#fef08a" opacity=".55"/><circle cx="380" cy="110" r="46" fill="#fb923c" opacity=".42"/></g></svg>"##,
    },
    DefaultWallpaperSpec {
        id: "synthwave-horizon",
        title_ru: "Закат Synthwave",
        title_en: "Synthwave Sunset Grid",
        title_tr: "Synthwave Gün Batımı",
        is_live: true,
        project_json: r##"{
  "title": "Synthwave Sunset Grid",
  "type": "web",
  "file": "index.html",
  "preview": "preview.svg",
  "tags": ["Retro", "Cyberpunk", "Music"],
  "general": {
    "supportsaudioprocessing": true,
    "properties": {
      "schemecolor": { "order": 0, "text": "Grid Neon Color", "type": "color", "value": "0.96 0.24 0.62" },
      "suncolor": { "order": 1, "text": "Sun Accent Color", "type": "color", "value": "1 0.78 0.28" },
      "speed": { "order": 2, "text": "Grid Speed", "type": "slider", "min": 0.2, "max": 3.0, "step": 0.1, "value": 1.0 }
    }
  }
}"##,
        index_html: r##"<!doctype html><html><head><meta charset="utf-8"><style>html,body,canvas{margin:0;width:100%;height:100%;overflow:hidden;background:#0e031f;display:block}</style></head><body><canvas id="c"></canvas><script>
const c=document.getElementById("c"),ctx=c.getContext("2d");
let W=0,H=0,paused=false,t=0,last=performance.now(),bass=0;
let cfg={grid:[245,61,158],sun:[255,199,71],speed:1};
function parseCol(s){const p=String(s).split(" ").map(Number);return p.length>=3?p.slice(0,3).map(v=>Math.round(Math.max(0,Math.min(1,v))*255)):[245,61,158];}
function resize(){W=c.width=innerWidth;H=c.height=innerHeight;}
addEventListener("resize",resize);resize();
window.wallpaperPropertyListener={
  applyUserProperties(p){
    if(p.schemecolor)cfg.grid=parseCol(p.schemecolor.value);
    if(p.suncolor)cfg.sun=parseCol(p.suncolor.value);
    if(p.speed)cfg.speed=Number(p.speed.value)||1;
  },
  setPaused(v){paused=!!v;if(!paused)last=performance.now();}
};
window.wallpaperRegisterAudioListener(arr=>{
  if(!arr||arr.length<16)return;
  let sum=0;for(let i=0;i<10;i++)sum+=(arr[i]||0)+(arr[64+i]||0);
  bass=bass*0.75+Math.min(1,sum/10)*0.25;
});
function draw(now){
  requestAnimationFrame(draw);
  if(paused)return;
  const dt=Math.min(0.05,(now-last)/1000);last=now;t+=dt*cfg.speed;
  const hor=H*0.58;
  const sky=ctx.createLinearGradient(0,0,0,hor);
  sky.addColorStop(0,"#0d031d");sky.addColorStop(0.55,"#2c0b47");sky.addColorStop(1,`rgba(${cfg.grid[0]},${cfg.grid[1]},${cfg.grid[2]},0.42)`);
  ctx.fillStyle=sky;ctx.fillRect(0,0,W,hor);
  const r=Math.min(W,H)*(0.17+bass*0.035);
  const sg=ctx.createLinearGradient(W/2,hor-r*1.6,W/2,hor+r*0.2);
  sg.addColorStop(0,`rgb(${cfg.sun[0]},${cfg.sun[1]},${cfg.sun[2]})`);
  sg.addColorStop(0.65,`rgb(${cfg.grid[0]},${cfg.grid[1]},${cfg.grid[2]})`);
  sg.addColorStop(1,"#7e22ce");
  ctx.save();ctx.beginPath();ctx.arc(W/2,hor-r*0.35,r,0,6.283);ctx.clip();
  ctx.fillStyle=sg;ctx.fillRect(W/2-r,hor-r*1.4,r*2,r*2);
  ctx.fillStyle="#24083a";
  for(let i=0;i<6;i++){const sy=hor-r*0.18+i*r*0.12;ctx.fillRect(W/2-r,sy,r*2,2+i*1.6);}
  ctx.restore();
  ctx.fillStyle="#0a0216";ctx.fillRect(0,hor,W,H-hor);
  ctx.strokeStyle=`rgba(${cfg.grid[0]},${cfg.grid[1]},${cfg.grid[2]},0.75)`;ctx.lineWidth=1.5;
  const cols=16;
  for(let i=-cols;i<=cols;i++){
    ctx.beginPath();ctx.moveTo(W/2+i*W*0.04,hor);ctx.lineTo(W/2+i*W*0.26,H);ctx.stroke();
  }
  const rows=14,off=(t*0.85)%1;
  for(let i=0;i<rows;i++){
    const f=(i+off)/rows;const y=hor+Math.pow(f,2.35)*(H-hor);
    ctx.beginPath();ctx.moveTo(0,y);ctx.lineTo(W,y);ctx.stroke();
  }
  const glow=ctx.createLinearGradient(0,hor-18,0,hor+24);
  glow.addColorStop(0,"transparent");
  glow.addColorStop(0.5,`rgba(${cfg.grid[0]},${cfg.grid[1]},${cfg.grid[2]},${0.45+bass*0.4})`);
  glow.addColorStop(1,"transparent");
  ctx.fillStyle=glow;ctx.fillRect(0,hor-18,W,42);
}
requestAnimationFrame(draw);
</script></body></html>"##,
        preview_svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><defs><linearGradient id="sky" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#110424"/><stop offset=".6" stop-color="#4c1159"/><stop offset="1" stop-color="#19052c"/></linearGradient><linearGradient id="sun" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#ffe066"/><stop offset=".55" stop-color="#ff4d8d"/><stop offset="1" stop-color="#a21caf"/></linearGradient></defs><rect width="640" height="360" fill="url(#sky)"/><circle cx="320" cy="175" r="76" fill="url(#sun)"/><rect x="0" y="210" width="640" height="150" fill="#0d031c"/><g stroke="#f43f97" stroke-opacity=".65" stroke-width="1.5"><line x1="0" y1="210" x2="640" y2="210"/><line x1="0" y1="226" x2="640" y2="226"/><line x1="0" y1="250" x2="640" y2="250"/><line x1="0" y1="286" x2="640" y2="286"/><line x1="0" y1="336" x2="640" y2="336"/><line x1="320" y1="210" x2="320" y2="360"/><line x1="320" y1="210" x2="180" y2="360"/><line x1="320" y1="210" x2="460" y2="360"/><line x1="320" y1="210" x2="40" y2="360"/><line x1="320" y1="210" x2="600" y2="360"/></g></svg>"##,
    },
    DefaultWallpaperSpec {
        id: "minimal-horizon-clock",
        title_ru: "Минималистичные часы",
        title_en: "Minimalist Glass Clock",
        title_tr: "Minimalist Cam Saat",
        is_live: true,
        project_json: r##"{
  "title": "Minimalist Glass Clock",
  "type": "web",
  "file": "index.html",
  "preview": "preview.svg",
  "tags": ["Relaxing", "Abstract"],
  "general": {
    "properties": {
      "schemecolor": { "order": 0, "text": "Accent Glow Color", "type": "color", "value": "0.23 0.51 0.96" },
      "use24h": { "order": 1, "text": "24-Hour Format", "type": "bool", "value": true },
      "showseconds": { "order": 2, "text": "Show Seconds", "type": "bool", "value": false }
    }
  }
}"##,
        index_html: r##"<!doctype html><html><head><meta charset="utf-8"><style>
html,body{margin:0;width:100%;height:100%;overflow:hidden;font-family:"Segoe UI Variable","Segoe UI",sans-serif;display:flex;align-items:center;justify-content:center;background:radial-gradient(circle at 50% 45%,#172542 0%,#080c15 70%);color:#f8fafc;}
.wrap{text-align:center;position:relative;padding:38px 64px;border-radius:28px;background:rgba(15,23,42,.38);border:1px solid rgba(148,163,184,.18);backdrop-filter:blur(16px);}
.time{font-size:clamp(64px,11vw,148px);font-weight:300;letter-spacing:.05em;line-height:1;}
.date{margin-top:14px;font-size:clamp(14px,1.8vw,24px);color:#94a3b8;letter-spacing:.22em;text-transform:uppercase;}
.glow{position:fixed;inset:0;pointer-events:none;opacity:.34;background:radial-gradient(circle,#3b82f6,transparent 70%);}
</style></head><body><div class="glow" id="glow"></div><div class="wrap"><div class="time" id="time">12:00</div><div class="date" id="date"></div></div><script>
const timeEl=document.getElementById("time"),dateEl=document.getElementById("date"),glowEl=document.getElementById("glow");
let cfg={accent:"rgb(59,130,246)",use24h:true,showSeconds:false},paused=false;
function parseCol(s){const p=String(s).split(" ").map(Number);return p.length>=3?`rgb(${p.slice(0,3).map(v=>Math.round(Math.max(0,Math.min(1,v))*255)).join(",")})`:"rgb(59,130,246)";}
function tick(){
  if(paused)return;
  const d=new Date();
  let h=d.getHours(),ampm="";
  if(!cfg.use24h){ampm=h>=12?" PM":" AM";h=h%12||12;}
  const pad=n=>String(n).padStart(2,"0");
  timeEl.textContent=`${pad(h)}:${pad(d.getMinutes())}${cfg.showSeconds?":"+pad(d.getSeconds()):""}${ampm}`;
  dateEl.textContent=d.toLocaleDateString(undefined,{weekday:"long",month:"long",day:"numeric"});
  glowEl.style.background=`radial-gradient(circle, ${cfg.accent}, transparent 70%)`;
}
window.wallpaperPropertyListener={
  applyUserProperties(p){
    if(p.schemecolor)cfg.accent=parseCol(p.schemecolor.value);
    if(p.use24h!==undefined)cfg.use24h=Boolean(p.use24h.value);
    if(p.showseconds!==undefined)cfg.showSeconds=Boolean(p.showseconds.value);
    tick();
  },
  setPaused(v){paused=!!v;if(!paused)tick();}
};
tick();setInterval(tick,1000);
</script></body></html>"##,
        preview_svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><defs><radialGradient id="g" cx=".5" cy=".5" r=".6"><stop offset="0" stop-color="#1e293b"/><stop offset="1" stop-color="#090d14"/></radialGradient></defs><rect width="640" height="360" fill="url(#g)"/><text x="320" y="195" text-anchor="middle" fill="#f8fafc" font-family="Segoe UI,sans-serif" font-size="78" font-weight="300" letter-spacing="6">14:30</text><text x="320" y="232" text-anchor="middle" fill="#94a3b8" font-family="Segoe UI,sans-serif" font-size="16" letter-spacing="4">FRAME-RUST LIVE</text></svg>"##,
    },
    DefaultWallpaperSpec {
        id: "audio-eclipse",
        title_ru: "Аудио-затмение (Eclipse)",
        title_en: "Audio Eclipse Visualizer",
        title_tr: "Audio Eclipse Halkası",
        is_live: true,
        project_json: r##"{
  "title": "Audio Eclipse Visualizer",
  "type": "web",
  "file": "index.html",
  "preview": "preview.svg",
  "tags": ["Music", "Abstract", "Technology"],
  "general": {
    "supportsaudioprocessing": true,
    "properties": {
      "schemecolor": { "order": 0, "text": "Primary Ring Color", "type": "color", "value": "0.22 0.74 0.97" },
      "accentcolor": { "order": 1, "text": "Peak Glow Color", "type": "color", "value": "0.66 0.33 0.97" },
      "sensitivity": { "order": 2, "text": "Audio Sensitivity", "type": "slider", "min": 0.4, "max": 3.0, "step": 0.1, "value": 1.3 }
    }
  }
}"##,
        index_html: r##"<!doctype html><html><head><meta charset="utf-8"><style>html,body,canvas{margin:0;width:100%;height:100%;overflow:hidden;background:#070a12;display:block}</style></head><body><canvas id="c"></canvas><script>
const c=document.getElementById("c"),ctx=c.getContext("2d");
let W=0,H=0,paused=false,rot=0,last=performance.now();
let cfg={c1:[56,189,248],c2:[168,85,247],sens:1.3};
const bars=new Float32Array(64),target=new Float32Array(64);
function parseCol(s){const p=String(s).split(" ").map(Number);return p.length>=3?p.slice(0,3).map(v=>Math.round(Math.max(0,Math.min(1,v))*255)):[56,189,248];}
function resize(){W=c.width=innerWidth;H=c.height=innerHeight;}
addEventListener("resize",resize);resize();
window.wallpaperPropertyListener={
  applyUserProperties(p){
    if(p.schemecolor)cfg.c1=parseCol(p.schemecolor.value);
    if(p.accentcolor)cfg.c2=parseCol(p.accentcolor.value);
    if(p.sensitivity)cfg.sens=Number(p.sensitivity.value)||1.3;
  },
  setPaused(v){paused=!!v;if(!paused)last=performance.now();}
};
window.wallpaperRegisterAudioListener(arr=>{
  if(!arr||arr.length<128)return;
  for(let i=0;i<64;i++)target[i]=Math.min(1.5,((arr[i]||0)+(arr[64+i]||0))*0.5*cfg.sens);
});
function draw(now){
  requestAnimationFrame(draw);
  if(paused)return;
  const dt=Math.min(0.05,(now-last)/1000);last=now;rot+=dt*0.14;
  ctx.fillStyle="#070a12";ctx.fillRect(0,0,W,H);
  let energy=0;
  for(let i=0;i<64;i++){bars[i]+=(target[i]-bars[i])*Math.min(1,dt*14);energy+=bars[i];}
  energy/=64;
  const cx=W/2,cy=H/2,baseR=Math.min(W,H)*(0.18+energy*0.03);
  const bg=ctx.createRadialGradient(cx,cy,baseR*0.2,cx,cy,baseR*2.4);
  bg.addColorStop(0,`rgba(${cfg.c2[0]},${cfg.c2[1]},${cfg.c2[2]},${0.18+energy*0.22})`);
  bg.addColorStop(1,"rgba(7,10,18,0)");
  ctx.fillStyle=bg;ctx.fillRect(0,0,W,H);
  ctx.save();ctx.translate(cx,cy);ctx.rotate(rot);
  for(let i=0;i<64;i++){
    const ang=(i/64)*Math.PI*2;
    const h=8+bars[i]*Math.min(W,H)*0.19;
    const tCol=Math.min(1,bars[i]);
    const col=[0,1,2].map(k=>Math.round(cfg.c1[k]+(cfg.c2[k]-cfg.c1[k])*tCol));
    ctx.strokeStyle=`rgb(${col[0]},${col[1]},${col[2]})`;
    ctx.lineWidth=Math.max(2,Math.min(W,H)*0.005);ctx.lineCap="round";
    ctx.beginPath();
    ctx.moveTo(Math.cos(ang)*baseR,Math.sin(ang)*baseR);
    ctx.lineTo(Math.cos(ang)*(baseR+h),Math.sin(ang)*(baseR+h));
    ctx.stroke();
  }
  ctx.beginPath();ctx.arc(0,0,baseR-3,0,6.283);ctx.fillStyle="#070a12";ctx.fill();
  ctx.strokeStyle=`rgba(${cfg.c1[0]},${cfg.c1[1]},${cfg.c1[2]},0.65)`;ctx.lineWidth=2;ctx.stroke();
  ctx.restore();
}
requestAnimationFrame(draw);
</script></body></html>"##,
        preview_svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><rect width="640" height="360" fill="#070a12"/><circle cx="320" cy="180" r="78" fill="#0b1222" stroke="#38bdf8" stroke-width="3"/><circle cx="320" cy="180" r="102" fill="none" stroke="#818cf8" stroke-width="10" stroke-dasharray="6 7" opacity=".85"/><circle cx="320" cy="180" r="118" fill="none" stroke="#38bdf8" stroke-width="4" stroke-dasharray="4 11" opacity=".55"/></svg>"##,
    },
];

pub fn find_spec(id: &str) -> Option<&'static DefaultWallpaperSpec> {
    ALL_SPECS.iter().find(|s| s.id == id)
}

pub fn live_specs() -> impl Iterator<Item = &'static DefaultWallpaperSpec> {
    ALL_SPECS.iter().filter(|s| s.is_live)
}

pub fn localized_title(spec: &DefaultWallpaperSpec) -> &'static str {
    match crate::lang!() {
        crate::Lang::Ru => spec.title_ru,
        crate::Lang::Tr => spec.title_tr,
        _ => spec.title_en,
    }
}

/// `%ProgramData%\Rustdows\Wallpapers`.
pub fn shared_wallpapers_dir() -> PathBuf {
    PathBuf::from(crate::launch::program_data_dir()).join(r"Rustdows\Wallpapers")
}

/// Returns the static `.bmp` path for `id`, checking the installed pack first and falling back to
/// generating it into `%LOCALAPPDATA%\rs-shell\defaults\<id>.bmp`.
pub fn ensure_static_bmp(id: &str, w: u32, h: u32) -> Result<PathBuf, String> {
    let installed = shared_wallpapers_dir().join("static").join(format!("{id}.bmp"));
    if installed.is_file() {
        return Ok(installed);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA missing".to_string())?;
    let dst = base.join(r"rs-shell\defaults").join(format!("{id}.bmp"));
    if !dst.is_file() {
        let bmp = render_wallpaper_bmp(id, w, h);
        crate::style::write_atomic_bytes(&dst, &bmp).map_err(|e| e.to_string())?;
    }
    Ok(dst)
}

/// Ensures a small `preview.bmp` exists for thumbnail display in `rust-settings`.
pub fn ensure_preview_bmp(id: &str) -> Option<PathBuf> {
    let shared = shared_wallpapers_dir().join("catalog").join(id).join("preview.bmp");
    if shared.is_file() {
        return Some(shared);
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    let dst = base.join(r"rs-shell\defaults").join(format!("{id}-preview.bmp"));
    if !dst.is_file() {
        let bmp = render_wallpaper_bmp(id, 640, 360);
        let _ = crate::style::write_atomic_bytes(&dst, &bmp);
    }
    dst.is_file().then_some(dst)
}

/// Installs the complete wallpaper pack (8 full-size static BMPs + 6 live catalog folders + `manifest.txt`) under `root`.
pub fn install_pack_into(root: &Path, full_w: u32, full_h: u32) -> Result<Vec<PathBuf>, String> {
    let static_dir = root.join("static");
    let catalog_dir = root.join("catalog");
    fs::create_dir_all(&static_dir).map_err(|e| format!("{}: {e}", static_dir.display()))?;
    fs::create_dir_all(&catalog_dir).map_err(|e| format!("{}: {e}", catalog_dir.display()))?;

    let mut written = Vec::new();
    for spec in ALL_SPECS {
        let bmp_path = static_dir.join(format!("{}.bmp", spec.id));
        let bytes = render_wallpaper_bmp(spec.id, full_w, full_h);
        crate::style::write_atomic_bytes(&bmp_path, &bytes).map_err(|e| format!("{}: {e}", bmp_path.display()))?;
        written.push(bmp_path);

        if spec.is_live {
            let dir = catalog_dir.join(spec.id);
            fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let proj = spec.project_json.replace("\"preview.svg\"", "\"preview.bmp\"");
            let proj_path = dir.join("project.json");
            let html_path = dir.join("index.html");
            let svg_path = dir.join("preview.svg");
            let prev_bmp_path = dir.join("preview.bmp");
            crate::style::write_atomic_bytes(&proj_path, proj.as_bytes()).map_err(|e| e.to_string())?;
            crate::style::write_atomic_bytes(&html_path, spec.index_html.as_bytes()).map_err(|e| e.to_string())?;
            crate::style::write_atomic_bytes(&svg_path, spec.preview_svg.as_bytes()).map_err(|e| e.to_string())?;
            let prev = render_wallpaper_bmp(spec.id, 640, 360);
            crate::style::write_atomic_bytes(&prev_bmp_path, &prev).map_err(|e| e.to_string())?;
            written.push(proj_path);
        }
    }
    let manifest = root.join("manifest.txt");
    let body = "rustdows-wallpapers 1\n";
    crate::style::write_atomic_bytes(&manifest, body.as_bytes()).map_err(|e| e.to_string())?;
    written.push(manifest);
    Ok(written)
}

/// Seeds missing entries of the 6 MIT Open Catalog live wallpapers into `<local_appdata>\frame-rust\catalog\<id>`
/// without overwriting any user-modified scene.
pub fn seed_frame_rust_user_catalog(local_appdata: &Path) -> Result<(), String> {
    let root = local_appdata.join("frame-rust").join("catalog");
    for spec in live_specs() {
        let dir = root.join(spec.id);
        let proj = dir.join("project.json");
        if proj.is_file() {
            continue;
        }
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        crate::style::write_atomic_bytes(&proj, spec.project_json.as_bytes()).map_err(|e| e.to_string())?;
        crate::style::write_atomic_bytes(&dir.join("index.html"), spec.index_html.as_bytes()).map_err(|e| e.to_string())?;
        crate::style::write_atomic_bytes(&dir.join("preview.svg"), spec.preview_svg.as_bytes()).map_err(|e| e.to_string())?;
        let prev_dst = dir.join("preview.bmp");
        let shared_prev = shared_wallpapers_dir().join("catalog").join(spec.id).join("preview.bmp");
        if shared_prev.is_file() && fs::copy(&shared_prev, &prev_dst).is_ok() {
            continue;
        }
        let prev = render_wallpaper_bmp(spec.id, 640, 360);
        crate::style::write_atomic_bytes(&prev_dst, &prev).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Finds `frame-rust.exe` for the target user (`local_appdata`) or system-wide installs.
pub fn find_frame_rust_exe_for_user(local_appdata: Option<&Path>) -> Option<PathBuf> {
    let mut cands = Vec::new();
    if let Some(la) = local_appdata {
        cands.push(la.join(r"Programs\frame-rust\frame-rust.exe"));
    }
    if let Some(la) = std::env::var_os("LOCALAPPDATA") {
        cands.push(PathBuf::from(la).join(r"Programs\frame-rust\frame-rust.exe"));
    }
    cands.push(PathBuf::from(crate::launch::program_files_dir()).join(r"frame-rust\frame-rust.exe"));
    cands.into_iter().find(|p| p.is_file())
}

/// Reads the currently active wallpaper path from `%APPDATA%\frame-rust\settings.json`.
pub fn active_frame_rust_wallpaper(appdata: &Path) -> Option<String> {
    let raw = fs::read_to_string(appdata.join(r"frame-rust\settings.json")).ok()?;
    let val = parse_json(&raw)?;
    let monitors = val.get_obj("monitors")?;
    let def = monitors.get_obj("default").or_else(|| {
        if let JsonVal::Obj(entries) = monitors {
            entries.first().map(|(_, v)| v)
        } else {
            None
        }
    })?;
    let wp = def.get_str("wallpaper_path")?;
    (!wp.trim().is_empty()).then(|| wp.to_string())
}

/// Pure JSON updater preserving all existing `frame-rust/settings.json` keys while updating
/// `monitors.default.wallpaper_path` (and existing monitor entries) to `wallpaper_dir`, or clearing on `None`.
pub fn update_frame_rust_settings_json(raw_json: &str, wallpaper_dir: Option<&str>) -> String {
    let mut root = parse_json(raw_json).filter(|v| matches!(v, JsonVal::Obj(_))).unwrap_or_else(|| {
        JsonVal::Obj(vec![
            ("version".into(), JsonVal::Num("1".into())),
            ("target_fps".into(), JsonVal::Num("60".into())),
            ("pause_on_fullscreen".into(), JsonVal::Bool(true)),
            ("pause_on_maximized".into(), JsonVal::Bool(true)),
            ("close_to_tray".into(), JsonVal::Bool(true)),
            ("monitors".into(), JsonVal::Obj(vec![])),
        ])
    });

    if let JsonVal::Obj(ref mut top) = root {
        let pos = top.iter().position(|(k, _)| k == "monitors");
        let monitors_idx = match pos {
            Some(i) => {
                if !matches!(top[i].1, JsonVal::Obj(_)) {
                    top[i].1 = JsonVal::Obj(vec![]);
                }
                i
            }
            None => {
                top.push(("monitors".into(), JsonVal::Obj(vec![])));
                top.len() - 1
            }
        };
        if let JsonVal::Obj(ref mut mons) = top[monitors_idx].1 {
            match wallpaper_dir {
                Some(path) => {
                    if mons.is_empty() {
                        mons.push((
                            "default".into(),
                            JsonVal::Obj(vec![
                                ("wallpaper_path".into(), JsonVal::Str(path.to_string())),
                                ("property_overrides".into(), JsonVal::Obj(vec![])),
                            ]),
                        ));
                    } else {
                        let mut updated_any = false;
                        for (_, entry) in mons.iter_mut() {
                            if let JsonVal::Obj(fields) = entry {
                                set_obj_field(fields, "wallpaper_path", JsonVal::Str(path.to_string()));
                                updated_any = true;
                            }
                        }
                        if !updated_any {
                            mons.push((
                                "default".into(),
                                JsonVal::Obj(vec![
                                    ("wallpaper_path".into(), JsonVal::Str(path.to_string())),
                                    ("property_overrides".into(), JsonVal::Obj(vec![])),
                                ]),
                            ));
                        }
                    }
                }
                None => {
                    mons.clear();
                }
            }
        }
    }
    root.to_pretty_json(0) + "\n"
}

fn set_obj_field(fields: &mut Vec<(String, JsonVal)>, key: &str, val: JsonVal) {
    if let Some((_, existing)) = fields.iter_mut().find(|(k, _)| k == key) {
        *existing = val;
    } else {
        fields.push((key.to_string(), val));
    }
}

/// Seeds the user's catalog, updates `%APPDATA%\frame-rust\settings.json`, restarts `frame-rust.exe` so it
/// loads the new wallpaper immediately, and ensures `rs-wallpaper.exe` steps aside.
pub fn activate_frame_rust(exe: &Path, appdata: &Path, local_appdata: &Path, id_or_dir: &Path) -> Result<(), String> {
    if crate::live_wallpaper::wallpaper_engine_running() {
        return Err("Wallpaper Engine is running; FrameRust will not override it.".into());
    }
    seed_frame_rust_user_catalog(local_appdata)?;
    let resolved = if let Some(spec) = find_spec(&id_or_dir.to_string_lossy()) {
        local_appdata.join("frame-rust").join("catalog").join(spec.id)
    } else if id_or_dir.is_file() && id_or_dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("project.json")) {
        let dir = id_or_dir.parent().unwrap_or(id_or_dir);
        if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
            let user_dir = local_appdata.join("frame-rust").join("catalog").join(name);
            if find_spec(name).is_some() && user_dir.is_dir() {
                user_dir
            } else {
                dir.to_path_buf()
            }
        } else {
            dir.to_path_buf()
        }
    } else if let Some(name) = id_or_dir.file_name().and_then(|n| n.to_str()) {
        let user_dir = local_appdata.join("frame-rust").join("catalog").join(name);
        if find_spec(name).is_some() && user_dir.is_dir() {
            user_dir
        } else {
            id_or_dir.to_path_buf()
        }
    } else {
        id_or_dir.to_path_buf()
    };

    let settings_file = appdata.join(r"frame-rust\settings.json");
    let raw = fs::read_to_string(&settings_file).unwrap_or_default();
    let updated = update_frame_rust_settings_json(&raw, Some(&resolved.to_string_lossy()));
    crate::style::write_atomic_bytes(&settings_file, updated.as_bytes()).map_err(|e| e.to_string())?;

    crate::live_wallpaper::off();
    crate::proc::kill_exe(exe);
    crate::launch::executable_args(exe, &[]);
    Ok(())
}

/// Clears active `frame-rust` monitor wallpapers and stops `frame-rust.exe` when running.
pub fn deactivate_frame_rust(exe: &Path, appdata: &Path) {
    if crate::proc::pids("frame-rust.exe").is_empty() {
        return;
    }
    let settings_file = appdata.join(r"frame-rust\settings.json");
    if settings_file.is_file() {
        if let Ok(raw) = fs::read_to_string(&settings_file) {
            let updated = update_frame_rust_settings_json(&raw, None);
            let _ = crate::style::write_atomic_bytes(&settings_file, updated.as_bytes());
        }
    }
    crate::proc::kill_exe(exe);
}

// ---------------------------------------------------------------------------
// Procedural 32-bit bottom-up BGRA BMP renderer (zero GDI deps, fast & crisp)
// ---------------------------------------------------------------------------

#[inline]
fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = clamp01((x - edge0) / (edge1 - edge0));
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = clamp01(t);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

#[inline]
fn add_rgb(dst: &mut [f32; 3], src: [f32; 3], w: f32) {
    if w > 0.0 {
        dst[0] += src[0] * w;
        dst[1] += src[1] * w;
        dst[2] += src[2] * w;
    }
}

#[inline]
fn mix_rgb(dst: &mut [f32; 3], src: [f32; 3], a: f32) {
    let a = clamp01(a);
    dst[0] = dst[0] * (1.0 - a) + src[0] * a;
    dst[1] = dst[1] * (1.0 - a) + src[1] * a;
    dst[2] = dst[2] * (1.0 - a) + src[2] * a;
}

fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^ (x >> 16)
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 1e-6 { clamp01(((px - ax) * dx + (py - ay) * dy) / len2) } else { 0.0 };
    let (cx, cy) = (ax + dx * t, ay + dy * t);
    ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt()
}

fn put_pixel(buf: &mut [u8], w: u32, h: u32, x: u32, y: u32, rgb: [f32; 3]) {
    if x >= w || y >= h {
        return;
    }
    let idx = 54 + ((h - 1 - y) as usize * w as usize + x as usize) * 4;
    buf[idx] = (clamp01(rgb[2]) * 255.0 + 0.5) as u8;
    buf[idx + 1] = (clamp01(rgb[1]) * 255.0 + 0.5) as u8;
    buf[idx + 2] = (clamp01(rgb[0]) * 255.0 + 0.5) as u8;
    buf[idx + 3] = 255;
}

fn blend_circle(buf: &mut [u8], w: u32, h: u32, cx: f32, cy: f32, r: f32, rgb: [f32; 3], alpha: f32, additive: bool) {
    let x0 = (cx - r - 1.0).floor().max(0.0) as u32;
    let y0 = (cy - r - 1.0).floor().max(0.0) as u32;
    let x1 = (cx + r + 1.0).ceil().min(w as f32 - 1.0) as u32;
    let y1 = (cy + r + 1.0).ceil().min(h as f32 - 1.0) as u32;
    let inv_r = 1.0 / r.max(0.5);
    for y in y0..=y1 {
        let dy = y as f32 - cy;
        for x in x0..=x1 {
            let dx = x as f32 - cx;
            let d = (dx * dx + dy * dy).sqrt() * inv_r;
            if d >= 1.0 {
                continue;
            }
            let fall = (1.0 - d * d).powf(1.5) * alpha;
            let idx = 54 + ((h - 1 - y) as usize * w as usize + x as usize) * 4;
            if additive {
                buf[idx] = (buf[idx] as f32 + rgb[2] * 255.0 * fall).min(255.0) as u8;
                buf[idx + 1] = (buf[idx + 1] as f32 + rgb[1] * 255.0 * fall).min(255.0) as u8;
                buf[idx + 2] = (buf[idx + 2] as f32 + rgb[0] * 255.0 * fall).min(255.0) as u8;
            } else {
                buf[idx] = (buf[idx] as f32 * (1.0 - fall) + rgb[2] * 255.0 * fall).min(255.0) as u8;
                buf[idx + 1] = (buf[idx + 1] as f32 * (1.0 - fall) + rgb[1] * 255.0 * fall).min(255.0) as u8;
                buf[idx + 2] = (buf[idx + 2] as f32 * (1.0 - fall) + rgb[0] * 255.0 * fall).min(255.0) as u8;
            }
            buf[idx + 3] = 255;
        }
    }
}

fn blend_line(buf: &mut [u8], w: u32, h: u32, ax: f32, ay: f32, bx: f32, by: f32, thickness: f32, rgb: [f32; 3], alpha: f32) {
    let pad = thickness + 1.5;
    let dx = bx - ax;
    let dy = by - ay;
    let w_max = w.saturating_sub(1) as f32;
    let h_max = h.saturating_sub(1) as f32;
    let mut blend_px = |x: u32, y: u32| {
        let d = dist_to_segment(x as f32, y as f32, ax, ay, bx, by);
        if d > thickness + 1.0 {
            return;
        }
        let a = (1.0 - smoothstep(thickness * 0.4, thickness + 1.0, d)) * alpha;
        let idx = 54 + ((h - 1 - y) as usize * w as usize + x as usize) * 4;
        buf[idx] = (buf[idx] as f32 + rgb[2] * 255.0 * a).min(255.0) as u8;
        buf[idx + 1] = (buf[idx + 1] as f32 + rgb[1] * 255.0 * a).min(255.0) as u8;
        buf[idx + 2] = (buf[idx + 2] as f32 + rgb[0] * 255.0 * a).min(255.0) as u8;
        buf[idx + 3] = 255;
    };
    if dx.abs() >= dy.abs() {
        let (x0, y0, x1, y1) = if ax <= bx { (ax, ay, bx, by) } else { (bx, by, ax, ay) };
        let span = (x1 - x0).max(1e-4);
        let slope = (y1 - y0) / span;
        let perp = pad * (1.0 + slope * slope).sqrt();
        let ix0 = x0.sub_clamp(pad, w);
        let ix1 = x1.add_clamp(pad, w);
        for x in ix0..=ix1 {
            let cy = y0 + (x as f32 - x0).clamp(0.0, span) * slope;
            let iy0 = (cy - perp).floor().max(0.0).min(h_max) as u32;
            let iy1 = (cy + perp).ceil().max(0.0).min(h_max) as u32;
            for y in iy0..=iy1 {
                blend_px(x, y);
            }
        }
    } else {
        let (x0, y0, x1, y1) = if ay <= by { (ax, ay, bx, by) } else { (bx, by, ax, ay) };
        let span = (y1 - y0).max(1e-4);
        let slope = (x1 - x0) / span;
        let perp = pad * (1.0 + slope * slope).sqrt();
        let iy0 = y0.sub_clamp(pad, h);
        let iy1 = y1.add_clamp(pad, h);
        for y in iy0..=iy1 {
            let cx = x0 + (y as f32 - y0).clamp(0.0, span) * slope;
            let ix0 = (cx - perp).floor().max(0.0).min(w_max) as u32;
            let ix1 = (cx + perp).ceil().max(0.0).min(w_max) as u32;
            for x in ix0..=ix1 {
                blend_px(x, y);
            }
        }
    }
}

trait ClampCoord {
    fn sub_clamp(self, pad: f32, max: u32) -> u32;
    fn add_clamp(self, pad: f32, max: u32) -> u32;
}
impl ClampCoord for f32 {
    fn sub_clamp(self, pad: f32, max: u32) -> u32 {
        (self - pad).floor().max(0.0).min(max.saturating_sub(1) as f32) as u32
    }
    fn add_clamp(self, pad: f32, max: u32) -> u32 {
        (self + pad).ceil().max(0.0).min(max.saturating_sub(1) as f32) as u32
    }
}

/// Renders a crisp 32-bit bottom-up BGRA `BI_RGB` BMP for any wallpaper ID in `ALL_SPECS`.
pub fn render_wallpaper_bmp(id: &str, w: u32, h: u32) -> Vec<u8> {
    let w = w.max(16);
    let h = h.max(16);
    let img_bytes = (w as usize) * (h as usize) * 4;
    let file_size = 54 + img_bytes;
    let mut buf = vec![0u8; file_size];
    buf[0..2].copy_from_slice(b"BM");
    buf[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    buf[10..14].copy_from_slice(&54u32.to_le_bytes());
    buf[14..18].copy_from_slice(&40u32.to_le_bytes());
    buf[18..22].copy_from_slice(&(w as i32).to_le_bytes());
    buf[22..26].copy_from_slice(&(h as i32).to_le_bytes());
    buf[26..28].copy_from_slice(&1u16.to_le_bytes());
    buf[28..30].copy_from_slice(&32u16.to_le_bytes());
    buf[34..38].copy_from_slice(&(img_bytes as u32).to_le_bytes());

    let inv_w = 1.0 / (w.max(2) - 1) as f32;
    let inv_h = 1.0 / (h.max(2) - 1) as f32;
    let aspect = w as f32 / h as f32;

    for y in 0..h {
        let ny = y as f32 * inv_h;
        for x in 0..w {
            let nx = x as f32 * inv_w;
            let rgb = match id {
                "win10-hero" => {
                    let mut c = lerp_rgb([0.012, 0.043, 0.105], [0.032, 0.145, 0.36], ny * 0.65 + nx * 0.35);
                    let dx = nx - 0.56;
                    let dy = ny - 0.48;
                    let r = (dx * dx * aspect * aspect + dy * dy).sqrt();
                    let radial = (1.0 - clamp01(r * 1.45)).powf(2.0);
                    add_rgb(&mut c, [0.06, 0.48, 0.96], radial * 0.48);
                    // Four crisp diagonal volumetric panes evoking the classic Windows 10 Hero lighting
                    for (px0, slope, width, col, str_) in [
                        (0.46, 0.42, 0.075, [0.12, 0.64, 1.0], 0.55),
                        (0.56, -0.34, 0.06, [0.08, 0.46, 0.92], 0.42),
                        (0.39, 0.25, 0.04, [0.35, 0.80, 1.0], 0.36),
                        (0.64, 0.18, 0.09, [0.04, 0.28, 0.72], 0.32),
                    ] {
                        let d = ((nx - px0) - (ny - 0.5) * slope).abs();
                        let pane = (1.0 - smoothstep(0.0, width, d)) * smoothstep(0.02, 0.36, ny) * (1.0 - smoothstep(0.68, 0.98, ny));
                        add_rgb(&mut c, col, pane * str_);
                    }
                    let beam = (1.0 - smoothstep(0.0, 0.012, ((nx - 0.52) - (ny - 0.5) * 0.36).abs()))
                        * (1.0 - smoothstep(0.0, 0.45, (ny - 0.48).abs()));
                    add_rgb(&mut c, [0.55, 0.88, 1.0], beam * 0.65);
                    let vig = smoothstep(0.52, 1.18, ((nx - 0.5) * 1.3).powi(2) + ((ny - 0.5) * 1.2).powi(2));
                    mix_rgb(&mut c, [0.008, 0.02, 0.05], vig * 0.65);
                    c
                }
                "win11-bloom" => {
                    let mut c = lerp_rgb([0.028, 0.045, 0.095], [0.016, 0.026, 0.06], ny);
                    let ux = (nx - 0.5) * aspect;
                    let uy = ny - 0.52;
                    let r = (ux * ux + uy * uy).sqrt();
                    let ang = uy.atan2(ux);
                    // Multi-layered cosine-sculpted dark Bloom flower petals
                    for (petals, phase, rad, freq, col, alpha) in [
                        (5.0, 0.25, 0.44, 0.14, [0.07, 0.26, 0.72], 0.58),
                        (6.0, -0.55, 0.33, 0.10, [0.15, 0.40, 0.95], 0.52),
                        (5.0, 0.82, 0.24, 0.07, [0.34, 0.64, 1.0], 0.42),
                        (7.0, 1.35, 0.16, 0.045, [0.58, 0.82, 1.0], 0.28),
                    ] {
                        let edge = rad + (ang * petals + phase).cos() * freq;
                        let fold = 0.5 + 0.5 * (ang * petals + phase * 1.7 + r * 6.0).sin();
                        let mask = (1.0 - smoothstep(edge - 0.08, edge + 0.04, r)) * smoothstep(0.02, edge * 0.85, r);
                        add_rgb(&mut c, col, mask * alpha * (0.55 + 0.45 * fold));
                        let rim = 1.0 - smoothstep(0.0, 0.025, (r - edge + 0.02).abs());
                        add_rgb(&mut c, [0.55, 0.82, 1.0], rim * alpha * 0.28);
                    }
                    let core = (1.0 - clamp01(r * 2.8)).powf(2.2);
                    add_rgb(&mut c, [0.06, 0.18, 0.52], core * 0.45);
                    c
                }
                "aurora-borealis" => {
                    let mut c = lerp_rgb([0.012, 0.031, 0.078], [0.035, 0.095, 0.18], ny * 0.9);
                    for (b, col) in [
                        (0.0f32, [0.10, 0.95, 0.65]),
                        (1.0, [0.22, 0.74, 0.97]),
                        (2.0, [0.52, 0.32, 0.96]),
                        (3.0, [0.12, 0.88, 0.68]),
                    ] {
                        let base_y = 0.24 + b * 0.09;
                        let curve = base_y + (nx * 5.2 + b * 1.4).sin() * 0.07 + (nx * 9.1 - b * 1.8).cos() * 0.035;
                        let dy = (ny - curve).abs();
                        let glow = (1.0 - smoothstep(0.0, 0.16, dy)).powf(1.8);
                        add_rgb(&mut c, col, glow * 0.34);
                    }
                    let m_y = 0.82 - (nx * 11.0).sin().abs() * 0.07 - (nx * 4.5 + 0.6).cos().abs() * 0.05;
                    if ny > m_y {
                        let t = smoothstep(m_y, m_y + 0.01, ny);
                        mix_rgb(&mut c, [0.012, 0.024, 0.055], t);
                    }
                    c
                }
                "orbital-constellation" => {
                    let mut c = lerp_rgb([0.025, 0.042, 0.082], [0.04, 0.068, 0.125], ny);
                    let r = ((nx - 0.5) * (nx - 0.5) + (ny - 0.5) * (ny - 0.5)).sqrt();
                    add_rgb(&mut c, [0.08, 0.32, 0.58], (1.0 - clamp01(r * 1.4)).powf(2.0) * 0.25);
                    c
                }
                "bokeh-drift" => {
                    let mut c = lerp_rgb([0.04, 0.024, 0.016], [0.09, 0.048, 0.02], ny);
                    let r = ((nx - 0.45) * (nx - 0.45) + (ny - 0.5) * (ny - 0.5)).sqrt();
                    add_rgb(&mut c, [0.42, 0.20, 0.04], (1.0 - clamp01(r * 1.3)).powf(1.8) * 0.30);
                    c
                }
                "synthwave-horizon" => {
                    let hor = 0.58;
                    if ny < hor {
                        let t = ny / hor;
                        let mut c = if t < 0.55 {
                            lerp_rgb([0.05, 0.012, 0.114], [0.18, 0.043, 0.28], t / 0.55)
                        } else {
                            lerp_rgb([0.18, 0.043, 0.28], [0.58, 0.12, 0.42], (t - 0.55) / 0.45)
                        };
                        let ux = (nx - 0.5) * aspect;
                        let uy = ny - (hor - 0.06);
                        let dist = (ux * ux + uy * uy).sqrt();
                        let sun_r = 0.18;
                        if dist < sun_r {
                            let st = clamp01((uy + sun_r) / (2.0 * sun_r));
                            let stripe = if ny > hor - 0.14 && ((ny - (hor - 0.14)) * 46.0).sin() > 0.35 {
                                0.0
                            } else {
                                1.0
                            };
                            if stripe > 0.5 {
                                c = lerp_rgb([1.0, 0.78, 0.28], [0.96, 0.24, 0.62], st);
                            }
                        } else {
                            add_rgb(&mut c, [0.96, 0.24, 0.62], (1.0 - smoothstep(sun_r, sun_r + 0.14, dist)) * 0.35);
                        }
                        c
                    } else {
                        let f = clamp01((ny - hor) / (1.0 - hor));
                        let mut c = lerp_rgb([0.08, 0.02, 0.15], [0.025, 0.008, 0.06], f);
                        let glow = (1.0 - smoothstep(0.0, 0.08, ny - hor)) * 0.52;
                        add_rgb(&mut c, [0.96, 0.24, 0.62], glow);
                        // Perspective horizontal grid lines
                        let row_v = f.powf(0.42) * 12.0;
                        let row_d = (row_v.fract() - 0.5).abs();
                        if row_d < 0.035 {
                            add_rgb(&mut c, [0.96, 0.24, 0.62], 0.72 * (1.0 - row_d / 0.035));
                        }
                        // Perspective vertical grid lines
                        let col_v = (nx - 0.5) / (0.14 + f * 0.86) * 8.0;
                        let col_d = (col_v.fract().abs()).min(1.0 - col_v.fract().abs());
                        if col_d < 0.03 {
                            add_rgb(&mut c, [0.96, 0.24, 0.62], 0.68 * (1.0 - col_d / 0.03));
                        }
                        c
                    }
                }
                "minimal-horizon-clock" => {
                    let ux = (nx - 0.5) * aspect;
                    let uy = ny - 0.46;
                    let d = (ux * ux + uy * uy).sqrt();
                    let mut c = lerp_rgb([0.09, 0.145, 0.26], [0.03, 0.047, 0.082], clamp01(d * 1.15));
                    let ring = 1.0 - smoothstep(0.0, 0.06, (d - 0.28).abs());
                    add_rgb(&mut c, [0.23, 0.51, 0.96], ring * 0.26);
                    let halo = (1.0 - clamp01(d * 1.5)).powf(2.0);
                    add_rgb(&mut c, [0.23, 0.51, 0.96], halo * 0.18);
                    c
                }
                _ => {
                    // audio-eclipse
                    let ux = (nx - 0.5) * aspect;
                    let uy = ny - 0.5;
                    let d = (ux * ux + uy * uy).sqrt();
                    let ang = uy.atan2(ux);
                    let mut c = [0.027, 0.039, 0.071];
                    let base_r = 0.20;
                    if d < base_r {
                        let rim = smoothstep(base_r - 0.015, base_r, d);
                        add_rgb(&mut c, [0.22, 0.74, 0.97], rim * 0.75);
                    } else {
                        let halo = (1.0 - smoothstep(base_r, base_r + 0.35, d)).powf(2.0);
                        add_rgb(&mut c, [0.66, 0.33, 0.97], halo * 0.34);
                        let bars = 0.5 + 0.5 * (ang * 64.0).cos();
                        let len = base_r + 0.02 + (0.5 + 0.5 * (ang * 7.0).sin()) * 0.11;
                        if d < len && bars > 0.45 {
                            let mix = clamp01((d - base_r) / 0.13);
                            let col = lerp_rgb([0.22, 0.74, 0.97], [0.66, 0.33, 0.97], mix);
                            add_rgb(&mut c, col, (bars - 0.45) * 1.7);
                        }
                    }
                    c
                }
            };
            put_pixel(&mut buf, w, h, x, y, rgb);
        }
    }

    // Crisp deterministic overlay accents for starfields, constellation mesh, and bokeh orbs
    let scale = (w.min(h) as f32) / 360.0;
    match id {
        "aurora-borealis" => {
            for i in 0..110u32 {
                let sx = (hash_u32(i * 13 + 1) % 10000) as f32 / 10000.0 * w as f32;
                let sy = (hash_u32(i * 29 + 7) % 10000) as f32 / 10000.0 * h as f32 * 0.68;
                let r = (0.7 + (hash_u32(i * 41) % 100) as f32 / 75.0) * scale.max(0.8);
                let a = 0.35 + (hash_u32(i * 53) % 100) as f32 / 160.0;
                blend_circle(&mut buf, w, h, sx, sy, r, [0.92, 0.96, 1.0], a, true);
            }
        }
        "orbital-constellation" => {
            let pts: Vec<(f32, f32, f32)> = (0..38u32)
                .map(|i| {
                    let px = (hash_u32(i * 17 + 3) % 10000) as f32 / 10000.0 * w as f32;
                    let py = (hash_u32(i * 31 + 11) % 10000) as f32 / 10000.0 * h as f32;
                    let r = (1.9 + (hash_u32(i * 43) % 100) as f32 / 55.0) * scale.max(0.9);
                    (px, py, r)
                })
                .collect();
            let max_d = w.min(h) as f32 * 0.30;
            for i in 0..pts.len() {
                for j in (i + 1)..pts.len() {
                    let (ax, ay, _) = pts[i];
                    let (bx, by, _) = pts[j];
                    let d = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt();
                    if d < max_d {
                        let a = (1.0 - d / max_d) * 0.42;
                        blend_line(&mut buf, w, h, ax, ay, bx, by, 0.85 * scale.max(0.6), [0.22, 0.74, 0.97], a);
                    }
                }
            }
            for (px, py, r) in pts {
                blend_circle(&mut buf, w, h, px, py, r * 2.4, [0.22, 0.74, 0.97], 0.25, true);
                blend_circle(&mut buf, w, h, px, py, r, [0.88, 0.96, 1.0], 0.95, true);
            }
        }
        "bokeh-drift" => {
            for i in 0..32u32 {
                let z = 0.25 + (hash_u32(i * 19 + 5) % 1000) as f32 / 1300.0;
                let px = (hash_u32(i * 23 + 9) % 10000) as f32 / 10000.0 * w as f32;
                let py = (hash_u32(i * 37 + 13) % 10000) as f32 / 10000.0 * h as f32;
                let r = (22.0 + (hash_u32(i * 47) % 64) as f32) * z * scale.max(0.6);
                let mix = (hash_u32(i * 61) % 100) as f32 / 100.0;
                let col = lerp_rgb([0.96, 0.58, 0.08], [0.99, 0.85, 0.32], mix);
                blend_circle(&mut buf, w, h, px, py, r, col, 0.24 + mix * 0.14, true);
            }
        }
        "minimal-horizon-clock" => {
            // Subtle crisp luminous dot-ring suggesting the glass clock dial without blurry bitmap text
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.46;
            let rr = w.min(h) as f32 * 0.28;
            for i in 0..24 {
                let ang = (i as f32 / 24.0) * TAU;
                let dx = cx + ang.cos() * rr;
                let dy = cy + ang.sin() * rr;
                let rad = if i % 6 == 0 { 2.8 } else { 1.4 } * scale.max(0.8);
                blend_circle(&mut buf, w, h, dx, dy, rad, [0.75, 0.86, 1.0], if i % 6 == 0 { 0.85 } else { 0.42 }, true);
            }
        }
        _ => {}
    }

    buf
}

// ---------------------------------------------------------------------------
// Minimal dependency-free JSON DOM for preserving `frame-rust/settings.json`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get_obj(&self, key: &str) -> Option<&JsonVal> {
        if let JsonVal::Obj(entries) = self {
            entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }
    fn get_str(&self, key: &str) -> Option<&str> {
        if let JsonVal::Obj(entries) = self {
            entries.iter().find(|(k, _)| k == key).and_then(|(_, v)| match v {
                JsonVal::Str(s) => Some(s.as_str()),
                _ => None,
            })
        } else {
            None
        }
    }
    fn to_pretty_json(&self, indent: usize) -> String {
        match self {
            JsonVal::Null => "null".into(),
            JsonVal::Bool(b) => if *b { "true" } else { "false" }.into(),
            JsonVal::Num(n) => n.clone(),
            JsonVal::Str(s) => json_quote(s),
            JsonVal::Arr(items) => {
                if items.is_empty() {
                    return "[]".into();
                }
                let pad = "  ".repeat(indent + 1);
                let close = "  ".repeat(indent);
                let body = items
                    .iter()
                    .map(|v| format!("{pad}{}", v.to_pretty_json(indent + 1)))
                    .collect::<Vec<_>>()
                    .join(",\n");
                format!("[\n{body}\n{close}]")
            }
            JsonVal::Obj(entries) => {
                if entries.is_empty() {
                    return "{}".into();
                }
                let pad = "  ".repeat(indent + 1);
                let close = "  ".repeat(indent);
                let body = entries
                    .iter()
                    .map(|(k, v)| format!("{pad}{}: {}", json_quote(k), v.to_pretty_json(indent + 1)))
                    .collect::<Vec<_>>()
                    .join(",\n");
                format!("{{\n{body}\n{close}}}")
            }
        }
    }
}

fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn parse_val(&mut self) -> Option<JsonVal> {
        self.skip_ws();
        match self.peek()? {
            b'"' => self.parse_str().map(JsonVal::Str),
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b't' if self.b[self.i..].starts_with(b"true") => { self.i += 4; Some(JsonVal::Bool(true)) }
            b'f' if self.b[self.i..].starts_with(b"false") => { self.i += 5; Some(JsonVal::Bool(false)) }
            b'n' if self.b[self.i..].starts_with(b"null") => { self.i += 4; Some(JsonVal::Null) }
            b'-' | b'0'..=b'9' => self.parse_num(),
            _ => None,
        }
    }
    fn parse_str(&mut self) -> Option<String> {
        if self.peek()? != b'"' {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let ch = self.b[self.i];
            self.i += 1;
            if ch == b'"' {
                return Some(out);
            }
            if ch == b'\\' {
                let esc = *self.b.get(self.i)?;
                self.i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
                        self.i += 4;
                        let code = u32::from_str_radix(hex, 16).ok()?;
                        if let Some(c) = char::from_u32(code) {
                            out.push(c);
                        }
                    }
                    _ => return None,
                }
            } else {
                // Handle multi-byte UTF-8 sequence safely
                let start = self.i - 1;
                let width = match ch {
                    0..=0x7F => 1,
                    0xC0..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xF7 => 4,
                    _ => return None,
                };
                let slice = self.b.get(start..start + width)?;
                out.push_str(std::str::from_utf8(slice).ok()?);
                self.i = start + width;
            }
        }
        None
    }
    fn parse_num(&mut self) -> Option<JsonVal> {
        let start = self.i;
        while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
            self.i += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.i]).ok()?;
        Some(JsonVal::Num(s.to_string()))
    }
    fn parse_arr(&mut self) -> Option<JsonVal> {
        self.i += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Some(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.i += 1,
                b']' => { self.i += 1; return Some(JsonVal::Arr(items)); }
                _ => return None,
            }
        }
    }
    fn parse_obj(&mut self) -> Option<JsonVal> {
        self.i += 1;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Some(JsonVal::Obj(entries));
        }
        loop {
            self.skip_ws();
            let k = self.parse_str()?;
            self.skip_ws();
            if self.peek()? != b':' {
                return None;
            }
            self.i += 1;
            let v = self.parse_val()?;
            entries.push((k, v));
            self.skip_ws();
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => { self.i += 1; return Some(JsonVal::Obj(entries)); }
                _ => return None,
            }
        }
    }
}

fn parse_json(raw: &str) -> Option<JsonVal> {
    let clean = raw.trim_start_matches('\u{feff}');
    let mut p = JsonParser { b: clean.as_bytes(), i: 0 };
    let val = p.parse_val()?;
    p.skip_ws();
    (p.i == p.b.len()).then_some(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_crisp_bmp_for_every_builtin_spec() {
        assert_eq!(ALL_SPECS.len(), 8);
        assert_eq!(live_specs().count(), 6);
        for spec in ALL_SPECS {
            let bmp = render_wallpaper_bmp(spec.id, 64, 36);
            assert_eq!(&bmp[0..2], b"BM", "{}", spec.id);
            assert_eq!(bmp.len(), 54 + 64 * 36 * 4, "{}", spec.id);
            let mut distinct = std::collections::HashSet::new();
            for px in bmp[54..].chunks_exact(4) {
                assert_eq!(px[3], 255, "alpha must be opaque for {}", spec.id);
                distinct.insert((px[0], px[1], px[2]));
            }
            assert!(distinct.len() > 8, "wallpaper {} looks flat", spec.id);
        }
    }

    #[test]
    fn installs_pack_and_seeds_user_catalog_without_overwrite() {
        let root = std::env::temp_dir().join(format!("rustdows-wp-pack-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let pack_dir = root.join("pack");
        let files = install_pack_into(&pack_dir, 64, 36).unwrap();
        assert!(files.len() >= 15);
        assert!(pack_dir.join("manifest.txt").is_file());
        for spec in ALL_SPECS {
            assert!(pack_dir.join("static").join(format!("{}.bmp", spec.id)).is_file());
            if spec.is_live {
                let d = pack_dir.join("catalog").join(spec.id);
                assert!(d.join("project.json").is_file());
                assert!(d.join("index.html").is_file());
                assert!(d.join("preview.svg").is_file());
                assert!(d.join("preview.bmp").is_file());
            }
        }

        let user_local = root.join("local");
        let custom_dir = user_local.join(r"frame-rust\catalog\aurora-borealis");
        fs::create_dir_all(&custom_dir).unwrap();
        fs::write(custom_dir.join("project.json"), r#"{"custom":true}"#).unwrap();
        seed_frame_rust_user_catalog(&user_local).unwrap();
        assert_eq!(fs::read_to_string(custom_dir.join("project.json")).unwrap(), r#"{"custom":true}"#);
        assert!(user_local.join(r"frame-rust\catalog\synthwave-horizon\project.json").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn update_frame_rust_settings_json_preserves_existing_keys() {
        let raw = r#"{
  "version": 1,
  "language": "tr",
  "target_fps": 180,
  "favorites": ["c:/fav/aurora"],
  "music": { "visualizer_enabled": true },
  "monitors": {
    "default": {
      "wallpaper_path": "C:\\old\\path",
      "property_overrides": { "speed": 1.5 }
    }
  }
}"#;
        let updated = update_frame_rust_settings_json(raw, Some(r"C:\new\aurora-borealis"));
        assert!(updated.contains("\"target_fps\": 180"));
        assert!(updated.contains("\"language\": \"tr\""));
        assert!(updated.contains("\"favorites\": ["));
        assert!(updated.contains("\"visualizer_enabled\": true"));
        assert!(updated.contains("\"speed\": 1.5"));
        assert!(updated.contains(r"C:\\new\\aurora-borealis"));

        let cleared = update_frame_rust_settings_json(&updated, None);
        let parsed = parse_json(&cleared).unwrap();
        assert_eq!(parsed.get_obj("monitors"), Some(&JsonVal::Obj(vec![])));
        assert_eq!(parsed.get_str("language"), Some("tr"));

        let fresh = update_frame_rust_settings_json("", Some(r"C:\wp\orbital-constellation"));
        let parsed_fresh = parse_json(&fresh).unwrap();
        assert_eq!(
            parsed_fresh.get_obj("monitors").and_then(|m| m.get_obj("default")).and_then(|d| d.get_str("wallpaper_path")),
            Some(r"C:\wp\orbital-constellation"),
        );
    }
}
