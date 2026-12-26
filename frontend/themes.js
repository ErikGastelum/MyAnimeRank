/* The themes you make yourself (PRD 4.49). index.html and the tray mini-player
   both load this right after themes.css, before anything is drawn.

   A theme of yours is one of the six plus the colors you picked over it:
   {id, name, base, picks:{page:'#...', ...}}, kept in localStorage. Every other
   color follows from those, worked out again at each launch, so a color added
   to themes.css later reaches your themes too. Whatever you pick, text keeps
   the contrast tests/themes.rs asks of the six: a color that couldn't be read
   is lightened (dark themes) or darkened (light ones) just enough. */
"use strict";
try{document.documentElement.dataset.theme=localStorage.getItem('mar_theme')||'midnight';}catch(e){}

const MyThemes=(()=>{
  const KEY='mar_themes';
  // What can be picked, and the name it has in themes.css.
  const PICKS={page:'bg1',cards:'s1',text:'t1',accent:'accent',friend:'friend',good:'good',bad:'bad',warn:'warn',streak:'streak',fav:'fav'};

  /* ---- color math ---- */
  const isHex=s=>/^#[0-9a-f]{6}$/.test(s);
  // "#ABC", "abc" and "#aabbcc" are all colors; null when it isn't one.
  function readHex(s){
    s=String(s).trim().toLowerCase().replace(/^#/,'');
    if(/^[0-9a-f]{3}$/.test(s))s=s.replace(/./g,'$&$&');
    return isHex('#'+s)?'#'+s:null;
  }
  const toRgb=hex=>[1,3,5].map(i=>parseInt(hex.slice(i,i+2),16));
  const toHex=rgb=>'#'+rgb.map(v=>Math.round(Math.min(255,Math.max(0,v))).toString(16).padStart(2,'0')).join('');
  const linear=c=>{c/=255;return c<=.04045?c/12.92:((c+.055)/1.055)**2.4;};
  const gamma=c=>255*(c<=.0031308?12.92*c:1.055*c**(1/2.4)-.055);
  const luminance=hex=>{const [r,g,b]=toRgb(hex).map(linear);return .2126*r+.7152*g+.0722*b;};
  function contrast(a,b){const x=luminance(a),y=luminance(b);return (Math.max(x,y)+.05)/(Math.min(x,y)+.05);}
  // As color-mix(in srgb, a share, b) draws it.
  const mix=(a,b,share)=>{const x=toRgb(a),y=toRgb(b);return toHex(x.map((v,i)=>v*share+y[i]*(1-share)));};
  // OKLab: equal steps in it look equal, so shades keep their distances.
  function toLab(hex){
    const [r,g,b]=toRgb(hex).map(linear);
    const l=Math.cbrt(.4122214708*r+.5363325363*g+.0514459929*b),m=Math.cbrt(.2119034982*r+.6806995451*g+.1073969566*b),s=Math.cbrt(.0883024619*r+.2817188376*g+.6299787005*b);
    return [.2104542553*l+.793617785*m-.0040720468*s,1.9779984951*l-2.428592205*m+.4505937099*s,.0259040371*l+.7827717662*m-.808675766*s];
  }
  function labToRgb([L,a,b]){
    const l=(L+.3963377774*a+.2158037573*b)**3,m=(L-.1055613458*a-.0638541728*b)**3,s=(L-.0894841775*a-1.291485548*b)**3;
    return [4.0767416621*l-3.3077115913*m+.2309699292*s,-1.2684380046*l+2.6097574011*m-.3413193965*s,-.0041960863*l-.7034186147*m+1.707614701*s].map(c=>c<0?c*255:gamma(c));
  }
  const fromLab=lab=>toHex(labToRgb(lab));
  // As colorful as asked, or as a screen can show at that lightness.
  function strongest([L,a,b]){
    for(let k=1;k>0;k-=.05){
      const rgb=labToRgb([L,a*k,b*k]);
      if(rgb.every(v=>v>-.5&&v<255.5))return toHex(rgb);
    }
    return fromLab([L,0,0]);
  }
  const distance=(a,b)=>{const x=toLab(a),y=toLab(b);return Math.hypot(x[0]-y[0],x[1]-y[1],x[2]-y[2]);};
  // `hex` moved the way `from` moved to `to`.
  function shift(hex,from,to){
    if(from===to)return hex;
    const x=toLab(hex),a=toLab(from),b=toLab(to);
    return fromLab(x.map((v,i)=>v+b[i]-a[i]));
  }
  // The nearest shade of `hex`, going towards white or black, that is `ok`.
  function fit(hex,lighter,ok){
    const [L,a,b]=toLab(hex);
    for(let i=0;i<50;i++){
      const c=i?strongest([L+((lighter?1:0)-L)*i/50,a,b]):hex;
      if(ok(c))return c;
    }
    return lighter?'#ffffff':'#000000';
  }

  /* ---- the six themes, as themes.css has them ---- */
  const built={};
  try{
    for(const sheet of document.styleSheets){
      if(!/\bthemes\.css$/.test((sheet.href||'').split('?')[0]))continue;
      for(const rule of sheet.cssRules){
        const id=(/\[data-theme="?([a-z]+)"?\]/.exec(rule.selectorText)||[])[1];if(!id)continue;
        const colors={};
        for(const name of rule.style)if(name.startsWith('--')){
          const value=rule.style.getPropertyValue(name).trim();
          colors[name.slice(2)]=readHex(value)||value;
        }
        built[id]=colors;
      }
    }
  }catch(e){console.error('reading themes.css failed:',e);} // the six still work
  const isDark=page=>luminance(page)<.18; // where black and white stand out equally

  /* ---- every color of a theme, from its picks ---- */
  function colorsOf({base,picks}){
    const page=picks.page||built[base].bg1,dark=isDark(page);
    // A light page on a dark theme can't keep that theme's shades.
    const ref=dark===isDark(built[base].bg1)?built[base]:built[dark?'midnight':'daylight'];
    const c={...ref};
    const move=(names,from,to)=>{for(const n of names)c[n]=shift(ref[n],from,to);};

    // Surfaces stay far enough from the middle for colored text to read on them.
    const clear=hex=>dark?luminance(hex)<=.06:luminance(hex)>=.45;
    const under=['bg0','glow','fade','bar','bar2','thumb','thumb2'],over=['s2','s3','line','line2'];
    c.bg1=fit(page,!dark,p=>[p,...['bg0','glow',...(picks.cards?[]:['s1','s2','s3'])].map(n=>shift(ref[n],ref.bg1,p))].every(clear));
    move(under,ref.bg1,c.bg1);
    const cards=picks.cards||shift(ref.s1,ref.bg1,c.bg1);
    c.s1=fit(cards,!dark,s=>[s,shift(ref.s2,ref.s1,s),shift(ref.s3,ref.s1,s)].every(clear));
    move(over,ref.s1,c.s1);
    if(c.bg0!==ref.bg0){const alpha=/([\d.]+)\)$/.exec(ref.badge)[1];c.badge=`rgba(${toRgb(c.bg0)},${alpha})`;}

    const surfaces=['bg0','bg1','glow','s1','s2','s3'].map(n=>c[n]);
    const reads=(hex,least)=>surfaces.every(s=>contrast(hex,s)>=least);
    // Labels sit on a tint of their own color, too.
    const onTint=(hex,share,on)=>on.every(n=>contrast(hex,mix(hex,c[n],share))>=4.5);
    const text=(hex,least=4.5)=>fit(hex,dark,x=>reads(x,least));
    c.t1=text(picks.text||ref.t1,7);
    move(['t2','t3','t4','muted'],ref.t1,c.t1);
    c.t2=text(c.t2,5.5);c.t3=text(c.t3);c.t4=text(c.t4);
    c.muted=fit(c.muted,dark,x=>contrast(x,c.bg1)>=3);

    const label=(hex,share)=>fit(hex,dark,x=>reads(x,4.5)&&onTint(x,share,['bg1','glow','s1']));
    c.accent=label(picks.accent||ref.accent,.16);
    c.friend=text(picks.friend||ref.friend);
    c.good=text(picks.good||ref.good);
    c.bad=text(picks.bad||ref.bad);
    c.warn=label(picks.warn||ref.warn,.16);
    c.streak=text(picks.streak||ref.streak);
    c.fav=fit(picks.fav||ref.fav,dark,x=>reads(x,4.5)&&onTint(x,.18,['bg1','glow']));
    const pole=dark?'#000000':'#ffffff';
    if(c.accent!==ref.accent){
      c['accent-hover']=mix(c.accent,dark?'#ffffff':'#000000',.8);
      c['accent-dim']=mix(c.accent,pole,.62);
      c.on=mix(pole,c.accent,.9);
      c['on-soft']=mix(pole,c.accent,.78);
    }
    if(c.friend!==ref.friend)c['friend-dim']=mix(c.friend,c.bg1,.45);
    c.on=fit(c.on,!dark,x=>['accent','accent-hover','warn','streak'].every(n=>contrast(x,c[n])>=4.5));
    c['on-soft']=fit(c['on-soft'],!dark,x=>contrast(x,c.accent)>=4.5);
    for(let n=1;n<=8;n++)c['hue'+n]=fit(ref['hue'+n],dark,x=>contrast(x,c.bg1)>=3);
    return {dark,colors:c};
  }
  const css=t=>{const {dark,colors}=colorsOf(t);return `[data-theme="${t.id}"]{color-scheme:${dark?'dark':'light'};${Object.entries(colors).map(([n,v])=>`--${n}:${v}`).join(';')}}`;};

  /* ---- keeping them ---- */
  function read(){
    let saved=[];
    try{saved=JSON.parse(localStorage.getItem(KEY))||[];}catch(e){}
    return (Array.isArray(saved)?saved:[]).filter(t=>t&&/^my-[a-z0-9]+$/.test(t.id)&&typeof t.name==='string'&&Object.hasOwn(built,t.base)).map(t=>({
      id:t.id,name:t.name,base:t.base,
      picks:Object.fromEntries(Object.keys(PICKS).filter(k=>t.picks&&isHex(t.picks[k])).map(k=>[k,t.picks[k]])),
    }));
  }
  let list=[],draft=null;
  const sheet=document.head.appendChild(document.createElement('style'));
  function paint(){sheet.textContent=[...list,...(draft?[{...draft,id:'draft'}]:[])].map(css).join('\n');}
  function load(){list=read();paint();}
  load();
  // Another window of the app changed them.
  window.addEventListener('storage',e=>{if(e.key===KEY)load();});

  return {
    PICKS,built,colorsOf,readHex,distance,load,
    all:()=>list,
    // Throws when it can't be kept.
    save(next){localStorage.setItem(KEY,JSON.stringify(next));list=next;paint();},
    // The theme being made, worn by whatever has data-theme="draft"; null when done.
    preview(t){draft=t;paint();},
  };
})();
