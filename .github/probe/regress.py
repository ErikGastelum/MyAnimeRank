from lib import *
import sqlite3, base64, io, re
exe,label,part=sys.argv[1:4]
THEMES={'midnight':'#0c0d10','twilight':'#110e1f','sakura':'#1a0e17','lantern':'#15100a','daylight':'#f3f5f9','manga':'#f4f0e6','my-test1':'#123456'}
fails=0
def chk(name,ok,extra=''):
    global fails; fails+=not ok; say('PASS' if ok else 'FAIL',name,extra)
def b64(im,name):
    im=im.convert('RGB'); im.thumbnail((1024,768)); f=io.BytesIO(); im.save(f,'JPEG',quality=70); s=base64.b64encode(f.getvalue()).decode()
    say(f'IMG {name} '+s)
def prog(a,mid):
    c=sqlite3.connect(a.db); t=[r[0] for r in c.execute("select name from sqlite_master where type='table'")]
    try:
        for x in t:
            cols=[r[1] for r in c.execute(f'pragma table_info({x})')]
            if 'progress' in cols and 'anilist_id' in cols:
                r=c.execute(f'select progress from {x} where anilist_id=?',(mid,)).fetchone()
                if r: return r[0]
    finally: c.close()
def near(a,b,d=3):
    p=lambda s:[int(s[i:i+2],16) for i in (1,3,5)]; return all(abs(x-y)<=d for x,y in zip(p(a),p(b)))
def pages(port):
    from playwright.sync_api import sync_playwright
    pw=sync_playwright().start(); b=pw.chromium.connect_over_cdp(f'http://127.0.0.1:{port}'); return pw,b
def page(b,what):
    for c in b.contexts:
        for p in c.pages:
            if what in p.url or what=='main' and 'mini.html' not in p.url and 'tauri' in p.url: return p
def warm():
    configure(close_to_tray=True); a=App(exe); chk('starts',a.ready(9)); promote(); time.sleep(3); chk('tray icon on the taskbar',bool(a.tray()),a.tray()); return a
def opened(a,t=10): return wait(lambda:a.visible(a.mini),t,.01)
def pick(a,downs):
    a.click_tray(right=True); time.sleep(.8)
    for _ in range(downs): key(0x28)
    key(0x0D)
def neutral(): click(300,760 if False else 5); time.sleep(.4)

if part=='themes':
    warm().kill()
    for i,(t,bg) in enumerate(THEMES.items()):
        configure(close_to_tray=True)
        shutil.rmtree(LOGS+'/EBWebView',ignore_errors=True)  # each theme from a clean start
        a=App(exe,cdp=9333); a.ready(9); pw,b=pages(9333); m=page(b,'main')
        m.evaluate("()=>{localStorage.setItem('mar_themes',JSON.stringify([{id:'my-test1',name:'Test',base:'midnight',picks:{page:'#123456'}}]));MyThemes.load()}")
        m.evaluate("t=>wearTheme(t)",t); time.sleep(1.5)
        got=json.load(open(SET)).get('background'); 
        if t=='my-test1': bg=m.evaluate("()=>getComputedStyle(document.documentElement).getPropertyValue('--bg1').trim()")
        chk(f'{t}: saved for the windows',got and near('#%02x%02x%02x'%tuple(got),bg,0),got)
        b.close(); pw.stop(); time.sleep(8)
        pick(a,4)  # Quit, so the page's storage is written
        try: a.p.wait(12)
        except Exception: say('INFO did not quit')
        time.sleep(5); a.kill()  # the next copy is one nobody drives
        a=App(exe); a.ready(5); a.close_main(); time.sleep(1)
        stale=i%2==0
        if stale: shift(20*60)
        im=ImageGrab.grab(); back=hexpx(im,644+170,253+330)
        a.click_tray(); ok=opened(a); frames=[]
        if ok:
            r=inner(a.mini); e=time.monotonic()+1.5
            while time.monotonic()<e: frames.append(hexpx(ImageGrab.grab(r),170,330))
        time.sleep(1.5); alive=a.answers(8000)
        chk(f'{t}: stayed open',a.visible(a.mini))
        if not a.visible(a.mini): time.sleep(.6); a.click_tray(); opened(a); time.sleep(1.5)
        end=ImageGrab.grab(inner(a.mini)) if a.mini else shot('x')
        # What was behind it, or a mix with that while Windows fades it in, isn't a wrong color.
        mixed=lambda f:all(min(x,y)-3<=z<=max(x,y)+3 for x,y,z in zip(*[[int(q[i:i+2],16) for i in (1,3,5)] for q in (back,bg,f)]))
        odd=[f for f in frames if not near(f,bg) and not mixed(f)]; say('INFO behind it',back,'colors in order',list(dict.fromkeys(frames)),'at the end',hexpx(end,170,330))
        final=near(hexpx(end,170,330),bg); chk(f'{t}: right color once open',final); chk(f'{t}: first open{" after 20 min in the tray" if stale else ""}, right color from the first frame',bool(alive and not odd and final),f'want {bg}, {len(frames)} frames, odd {sorted(set(odd))}, alive {alive}')
        b64(end,'mini-'+t)
        if stale: unshift()
        a.kill()

def left():
    return subprocess.run('tasklist /fi "imagename eq msedgewebview2.exe" /nh',shell=True,capture_output=True,text=True).stdout.count('msedgewebview2')
if part in('persist','persistkill'):
    configure(close_to_tray=True); a=App(exe); a.ready(9); promote(); time.sleep(3); pick(a,4)
    try: a.p.wait(12)
    except Exception: a.kill()
    wait(lambda:not left(),15,.5); worn='midnight'
    for t in ['twilight','sakura','lantern','daylight','manga','midnight','twilight','lantern']:
        a=App(exe,cdp=9333); a.ready(7); pw,b=pages(9333); m=page(b,'main'); got=m.evaluate("()=>[localStorage.getItem('mar_theme'),document.documentElement.dataset.theme]")
        chk(f'{part}: started in {worn}',got[1]==worn,got)
        m.evaluate("t=>wearTheme(t)",t); say('INFO    set',t,'reads back',m.evaluate("()=>localStorage.getItem('mar_theme')")); b.close(); pw.stop(); time.sleep(8); worn=t
        if part=='persist':
            pick(a,4)
            try: a.p.wait(12); say('INFO    quit from the menu')
            except Exception: say('INFO    did not quit'); a.p.kill()
            wait(lambda:not left(),15,.5); say('INFO    webview processes left',left())
        else: a.kill()
if part=='mini':
    warm().kill(); configure(close_to_tray=True)
    a=App(exe,cdp=9333); chk('ready',a.ready(8)); a.close_main(); time.sleep(1); shift(20*60)
    a.click_tray(); opened(a); time.sleep(3); chk('first open after 20 min in the tray: main thread answers',a.answers())
    chk('  stayed open',a.visible(a.mini))
    if not a.visible(a.mini): a.click_tray(); opened(a); time.sleep(1.5)
    h=a.mini; o=rect(h); r=inner(h); tr=a.tray(); W_,H_=u.GetSystemMetrics(0),u.GetSystemMetrics(1)
    chk('340x460, on screen, above the taskbar',(r[2]-r[0],r[3]-r[1])==(340,460) and r[0]>=0 and r[2]<=W_ and r[3]<=tr[1],(r,tr,(W_,H_)))
    chk('placed over the icon',abs(o[0]-((tr[0]+tr[2])/2-170))<=1,(o,tr))
    b64(shot('mini-open'),'desktop')
    pw,b=pages(9333); mp=page(b,'mini.html'); m=page(b,'main'); chk('main page came back after starting over',m.evaluate("()=>state.connected&&!state.booting"))
    chk('lists what you watch','Paper Comets' in mp.inner_text('body'),repr(mp.inner_text('body')[:90]))
    p0=prog(a,1010); bx=mp.get_by_label('One more on Paper Comets').bounding_box()
    for _ in range(2): click(r[0]+bx['x']+bx['width']/2,r[1]+bx['y']+bx['height']/2); time.sleep(.3)
    time.sleep(2); chk('two real clicks on +1 are saved',prog(a,1010)==p0+2,(p0,prog(a,1010)))
    chk('the main page has the new count',m.evaluate("()=>library.find(x=>x.anilist_id===1010).progress")==p0+2)
    bx=mp.get_by_role('tab',name='Reading').bounding_box(); click(r[0]+bx['x']+30,r[1]+bx['y']+12); time.sleep(.6)
    chk('Reading tab',mp.get_by_role('tab',name='Reading').get_attribute('aria-selected')=='true'); mp.get_by_role('tab',name='Watching').click()
    m.evaluate("()=>wearTheme('daylight')"); time.sleep(1); chk('an open mini-player follows a theme change',near(hexpx(ImageGrab.grab(r),170,330),'#f3f5f9'),hexpx(ImageGrab.grab(r),170,330))
    b64(ImageGrab.grab(r),'mini-live-daylight')
    key(0x1B); chk('Escape hides it',bool(wait(lambda:not a.visible(h),3)))
    time.sleep(.6); a.click_tray(); chk('tray click opens it again',bool(opened(a,4))); time.sleep(1)
    a.click_tray(); time.sleep(1.2); chk('a second tray click closes it',not a.visible(h))
    time.sleep(.6); a.click_tray(); opened(a,4); time.sleep(1); neutral(); chk('a click elsewhere hides it',bool(wait(lambda:not a.visible(h),3)))
    for i in range(10): time.sleep(.5); a.click_tray(); time.sleep(.5)
    time.sleep(1); chk('20 s of clicking the icon: still answers, one mini-player',a.answers() and sum(t=='MyAnimeRank mini-player' for _,t,_,_ in wins(a.pid))==1)
    if not a.visible(h): time.sleep(.6); a.click_tray(); opened(a,4)
    time.sleep(1); mp.get_by_role('button',name='Nine Lives of Mio',exact=True).click(); time.sleep(2.5)
    chk('a title opens in the main window',a.visible(a.main) and not a.visible(h) and 'Nine Lives of Mio' in m.inner_text('body')); b64(shot('title'),'title-open')
    a.close_main(); time.sleep(1); shift(20*60); time.sleep(.5); a.click_tray(); chk('second long stay in the tray, mini-player already made',bool(opened(a)) and a.answers()); time.sleep(4)
    chk('main page started over again',m.evaluate("()=>state.connected&&!state.booting"))
    b.close(); pw.stop(); unshift(); a.kill()

if part=='tray':
    warm().kill(); configure(close_to_tray=True)
    a=App(exe); chk('ready',a.ready(6)); a.click_tray(right=True); time.sleep(1); b64(shot('menu'),'tray-menu'); key(0x1B); time.sleep(.5)
    a.close_main(); time.sleep(1); shift(20*60); pick(a,1)
    chk('first open from the menu after 20 min in the tray',bool(opened(a))); time.sleep(3); chk('  main thread answers',a.answers(8000)); unshift(); a.kill()
    a=App(exe); a.ready(6); a.close_main(); time.sleep(1); shift(20*60); pick(a,3); chk('Open MyAnimeRank after 20 min in the tray',bool(wait(lambda:a.visible(a.main),5))); time.sleep(3)
    chk('  main thread answers',a.answers()); a.click_tray(); chk('  then the first mini-player',bool(opened(a)) and a.answers()); neutral(); unshift()
    pick(a,4); 
    try: a.p.wait(10); q=True
    except Exception: q=False
    chk('Quit from the menu ends the app',q); a.kill()
    configure(close_to_tray=False); a=App(exe); a.ready(6); u.PostMessageW(a.main,0x10,0,0); time.sleep(4); b64(shot('close-ask'),'close-with-setting-off'); say('INFO close with the setting off: process running',a.p.poll() is None); a.kill()

if part=='widget':
    warm().kill(); configure(close_to_tray=True)
    a=App(exe); a.ready(6); pick(a,2); w=wait(lambda:a.visible(a.widget) and a.widget,8); chk('Desktop widget from the menu',bool(w)); time.sleep(3)
    chk('  saved as on',json.load(open(SET))['widget']['on']); chk('  answers',a.answers())
    a.close_main(); time.sleep(1); r=rect(w); chk('  in the top right corner',r[1]==24 and r[0]==u.GetSystemMetrics(0)-340-24,r); b64(shot('widget'),'widget-on'); a.kill()
    for n in range(1,4):
        a=App(exe); a.ready(6); w=wait(lambda:a.visible(a.widget) and a.widget,8); chk(f'#{n} widget comes back at launch',bool(w)); a.close_main(); time.sleep(1); shift(20*60)
        a.click_tray(); chk(f'#{n} widget on, 20 min in the tray, first mini-player',bool(opened(a))); time.sleep(3); chk('  stayed open',a.visible(a.mini)); chk('  main thread answers, widget still there',a.answers(8000) and a.visible(w))
        if n==1: b64(shot('both'),'widget-and-mini')
        neutral(); unshift()
        if n==3:
            pick(a,2); chk('widget off from the menu',bool(wait(lambda:not a.visible(w),6))); time.sleep(1); chk('  app keeps running in the tray',a.p.poll() is None and a.answers()); chk('  saved as off',not json.load(open(SET))['widget']['on'])
            a.click_tray(); chk('  mini-player opens',bool(opened(a)) and a.answers())
        a.kill()
    # opening the widget itself right after a long stay in the tray
    configure(close_to_tray=True); a=App(exe); a.ready(6); a.close_main(); time.sleep(1); shift(20*60); pick(a,2); chk('first widget after 20 min in the tray',bool(wait(lambda:a.visible(a.widget),8))); time.sleep(2); a.click_tray(); chk('  and the first mini-player after it',bool(opened(a))); time.sleep(3); chk('  main thread answers',a.answers(8000)); unshift(); a.kill()
if part=='overflow':
    # As Windows 11 has it until you change it: the icon is behind the arrow.
    configure(close_to_tray=True); a=App(exe); a.ready(15); a.kill()
    for n in range(1,6):
        a=App(exe); a.ready(6); a.close_main(); time.sleep(1); shift(20*60); r=a.tray()
        if r and r[1]>=720: a.click_tray(); time.sleep(1.5)
        q=a.tray(); chk(f'#{n} icon is in the overflow',bool(q) and q[3]<=720,(r,q)); a.click_tray(); time.sleep(4)
        v,al=a.visible(a.mini),a.answers(8000); chk(f'#{n} first open from there after 20 min: open after 4 s, main thread answers',v and al,(v,al))
        if n==1: b64(shot('overflow'),'overflow-'+label)
        neutral(); chk('  a click elsewhere closes it',bool(wait(lambda:not a.visible(a.mini),3))); unshift(); a.kill()
PAD=None
def pad():
    global PAD
    if not PAD:
        subprocess.Popen(['notepad.exe']); 
        def f():
            r=[]
            @C.WINFUNCTYPE(W.BOOL,W.HWND,W.LPARAM)
            def cb(h,_):
                c=C.create_unicode_buffer(80); u.GetClassNameW(h,c,80)
                if c.value=='Notepad' and u.IsWindowVisible(h): r.append(h)
                return True
            u.EnumWindows(cb,0); return r and r[0]
        PAD=wait(f,15); time.sleep(1); u.MoveWindow(W.HWND(PAD),40,120,450,350,True); time.sleep(.5)
    return PAD
def held(mod,vk):
    send(INP(1,UU(k=KI(mod,0,0,0,0)))); time.sleep(.05); key(vk); send(INP(1,UU(k=KI(mod,0,2,0,0)))); time.sleep(.2)
def away(how,a=None):
    if how=='widget': w=inner(a.widget); click(w[0]+60,w[1]+15)
    if how=='desktop': click(300,5)
    if how=='app': click(250,300)
    if how=='taskbar': click(60,744)
    if how=='win': key(0x5B)
    if how=='alttab': held(0x12,0x09)
    if how=='wind': held(0x5B,0x44)
    if how=='escape': key(0x1B)
def undo(how):
    if how=='win': key(0x1B)
    if how=='wind': held(0x5B,0x44)
    time.sleep(.7)
def clocks(): return f'clock {time.time():.2f} steady {time.monotonic():.2f} difference {time.time()-time.monotonic():.3f}'
def fg():
    h=u.GetForegroundWindow(); t=C.create_unicode_buffer(80); c=C.create_unicode_buffer(80); u.InternalGetWindowText(h,t,80); u.GetClassNameW(h,c,80); return f'{c.value}|{t.value[:30]}'
def watch(a,name,secs=6):
    t0=time.monotonic(); last=None; seen=False
    while time.monotonic()-t0<secs:
        v=(a.visible(a.mini),fg())
        if v!=last: say(f'INFO    {time.monotonic()-t0:5.2f}s mini={v[0]} focus={v[1]}'); last=v
        seen|=v[0]; time.sleep(.01)
    chk(f'{name}: opened, and still there after {secs} s',seen and a.visible(a.mini)); 
if part=='stay':
    warm().kill()
    for widget_on in (False,True):
        for stale in (False,True):
            if stale and label=='before': continue
            for n in (1,2,3):
                configure(close_to_tray=True,widget={'on':widget_on,'pinned':False,'position':None})
                a=App(exe); a.ready(6); a.close_main(); time.sleep(1.5)
                if stale: shift(20*60)
                nm=f'widget {"on" if widget_on else "off"}, {"20 min" if stale else "just"} in the tray #{n}'
                a.click_tray(); watch(a,nm)
                if n==1: b64(shot('stay'),f'stay-{label}-{int(widget_on)}{int(stale)}')
                neutral(); time.sleep(1); a.click_tray(); watch(a,nm+', opened again',4)
                unshift(); a.kill()
EV=[]
def hooks():
    import threading
    PROC=C.WINFUNCTYPE(None,W.HANDLE,W.DWORD,W.HWND,W.LONG,W.LONG,W.DWORD,W.DWORD)
    names={3:'FOREGROUND',0x8002:'SHOW',0x8003:'HIDE',0x8005:'FOCUS'}
    def cb(_,e,h,obj,ch,th,tm):
        if e in names and (obj==0 or e==0x8005) and h:
            t=C.create_unicode_buffer(60); c=C.create_unicode_buffer(60); u.InternalGetWindowText(h,t,60); u.GetClassNameW(h,c,60); r=u.GetAncestor(h,2); rt=C.create_unicode_buffer(60); u.InternalGetWindowText(r,rt,60)
            if e in (3,0x8005) or t.value.startswith('MyAnimeRank'): EV.append((time.monotonic(),names[e],c.value,t.value[:30],rt.value[:30]))
    cb=PROC(cb); hooks.keep=cb
    def run():
        u.SetWinEventHook.argtypes=[W.DWORD,W.DWORD,W.HANDLE,PROC,W.DWORD,W.DWORD,W.DWORD]
        u.SetWinEventHook(3,3,None,cb,0,0,0); u.SetWinEventHook(0x8002,0x8005,None,cb,0,0,0)
        m=W.MSG()
        while u.GetMessageW(C.byref(m),None,0,0)>0: u.DispatchMessageW(C.byref(m))
    threading.Thread(target=run,daemon=True).start(); time.sleep(.5)
if part in('first','second','fresh','wfirst','wfresh','pfirst','pfresh'):
    warm().kill(); pad(); hooks(); good=0; shut=back=tried=0; N=20 if 'fresh' in part or label=='after' else 10
    for n in range(1,N+1):
        configure(close_to_tray=True,widget={'on':part[0] in 'wp','pinned':part[0]=='p','position':None}); a=App(exe); a.ready(6); a.close_main(); time.sleep(1.5)
        if part=='second': a.click_tray(); opened(a); time.sleep(2); neutral(); time.sleep(1)
        if 'fresh' not in part: shift(20*60)
        EV.clear(); t0=time.monotonic(); a.click_tray(); time.sleep(5)
        v=a.visible(a.mini); good+=v; say(f'INFO {part} #{n}: still open after 5 s: {v}, answers {a.answers()}')
        if not v or n==1:
            for e in list(EV): say(f'INFO    {e[0]-t0:6.3f} {e[1]:10} {e[2]} | {e[3]} | in {e[4]}')
        if not v:
            a.click_tray(); time.sleep(2); say('INFO    a second click opens it:',a.visible(a.mini))
        else:
            ways=('desktop','app','taskbar','escape')+(('widget',) if part[0] in 'wp' else ()); how=ways[n%len(ways)]; tried+=1; before=clocks(); EV.clear(); away(how,a); c=bool(wait(lambda:not a.visible(a.mini),3)); shut+=c
            time.sleep(.9); a.click_tray(); o=bool(opened(a,4)); time.sleep(1); o=o and a.visible(a.mini); back+=o
            if not(c and o): say(f'FAIL closed by {how}: {c}, reopened: {o}',before,'|',clocks(),fg(),[(e[1],e[2],e[3]) for e in EV])
        unshift(); a.kill()
    say(f'RESULT {label} {part}: stayed open {good} of {N}; then closed by a click elsewhere or Escape {shut} of {tried}, reopened {back} of {tried}')
if part in('cycle','wcycle','pcycle'):
    # Open, close, reopen, over and over. This never touches the clock.
    warm().kill(); pad(); hooks(); c0=time.time()-time.monotonic(); n=bad=0; import random; random.seed(int(time.time()))
    for launch in range(1,11):
        configure(close_to_tray=True,widget={'on':part[0] in 'wp','pinned':part[0]=='p','position':None}); a=App(exe); a.ready(6); a.close_main(); time.sleep(1)
        for i in range(24):
            ways=('desktop','app','taskbar','escape','icon')+(('widget',) if part[0] in 'wp' else ()); how=ways[i%len(ways)]; pause=random.choice([.6,.8,1.2,2.5]); n+=1; c1=clocks(); EV.clear()
            a.click_tray(); o=bool(opened(a,4)); time.sleep(random.choice([.3,.7,1.5])); s1=a.visible(a.mini)
            if how=='icon': a.click_tray()
            else: away(how,a)
            c=bool(wait(lambda:not a.visible(a.mini),3)); time.sleep(.25); c=c and not a.visible(a.mini)
            if not(o and s1 and c): bad+=1; say(f'FAIL launch {launch} round {i} {how}: opened {o}, stayed {s1}, closed {c}; {c1} | {clocks()} | {fg()}',[(round(e[0]%1000,2),)+e[1:4] for e in EV]); shot(f'cycle{n}')
            time.sleep(pause)
        if not a.answers(): bad+=1; say('FAIL main thread does not answer')
        a.kill()
    say(f'RESULT {label} {part}: {n} rounds, {bad} bad; the clock moved {time.time()-time.monotonic()-c0:.3f} s against the steady one')
if part=='away':
    warm().kill(); pad(); hooks()
    for n in range(1,4):
        configure(close_to_tray=True,widget={'on':n==3,'pinned':n==3,'position':None}); a=App(exe); a.ready(6); a.close_main(); time.sleep(1.5)
        a.click_tray(); opened(a); time.sleep(1.5); chk(f'#{n} first open stays',a.visible(a.mini)); key(0x1B); chk('  Escape works at once, without a click in it',bool(wait(lambda:not a.visible(a.mini),2))); time.sleep(.8)
        for how in ('desktop','app','taskbar','win','alttab','wind'):
            if how=='alttab': click(250,300); time.sleep(.7)
            a.click_tray(); o=bool(opened(a,4)); time.sleep(1); o=o and a.visible(a.mini); EV.clear(); away(how); c=bool(wait(lambda:not a.visible(a.mini),3)); chk(f'#{n} opens, then goes on {how}',o and c,(o,c,fg(),'' if o and c else [(e[1],e[2],e[3]) for e in EV])); undo(how)
        a.click_tray(); opened(a,4); time.sleep(1); r=inner(a.mini)
        for _ in range(3): click(r[0]+170,r[1]+330); time.sleep(.3); click(r[0]+230,r[1]+25); time.sleep(.3); click(r[0]+80,r[1]+25); time.sleep(.3)
        chk(f'#{n} clicks inside keep it open',a.visible(a.mini)); a.click_tray(right=True); time.sleep(1); say('INFO with the tray menu open, mini-player visible:',a.visible(a.mini)); key(0x1B); time.sleep(.5); neutral(); chk('  gone after a click elsewhere',bool(wait(lambda:not a.visible(a.mini),3)))
        if n==3:
            time.sleep(.8); a.click_tray(); opened(a,4); time.sleep(1); w=inner(a.widget); click(w[0]+60,w[1]+15); chk('  a click on the widget closes it',bool(wait(lambda:not a.visible(a.mini),3)))
        time.sleep(.8); a.click_tray(); opened(a,4); time.sleep(1); subprocess.Popen(['mspaint.exe']) if False else u.SetForegroundWindow(W.HWND(PAD)); time.sleep(1.5); say('INFO after another app is brought forward by a program: mini visible',a.visible(a.mini),'front',fg())
        neutral(); a.kill()
if part=='widget2':
    warm().kill(); configure(close_to_tray=True,widget={'on':True,'pinned':False,'position':None})
    a=App(exe); a.ready(6); w=wait(lambda:a.visible(a.widget) and a.widget,8); say('INFO widget rect',rect(w)); a.close_main(); time.sleep(1); a.click_tray(); opened(a); say('INFO mini rect',rect(a.mini)); time.sleep(1); neutral()
    pick(a,2); chk('widget off from the menu',bool(wait(lambda:not a.visible(w),6))); time.sleep(1); chk('  app keeps running in the tray',a.p.poll() is None and a.answers()); a.click_tray(); chk('  mini-player opens',bool(opened(a)) and a.answers()); time.sleep(1); neutral(); time.sleep(1)
    shift(-20*60); a.click_tray(); chk('after the clock is set back 20 min, a tray click opens the mini-player',bool(opened(a,4))); unshift(); a.kill()
say(f'PART {part} on {label}: {fails} failed')
