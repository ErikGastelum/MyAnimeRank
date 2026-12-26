import ctypes as C, ctypes.wintypes as W, os, sys, time, json, subprocess, shutil, glob, winreg
from PIL import ImageGrab
u=C.WinDLL('user32',use_last_error=True); k=C.WinDLL('kernel32',use_last_error=True); sh=C.WinDLL('shell32')
u.SetProcessDpiAwarenessContext.argtypes=[C.c_void_p]; u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
u.SendMessageTimeoutW.argtypes=[W.HWND,W.UINT,W.WPARAM,W.LPARAM,W.UINT,W.UINT,C.POINTER(C.c_size_t)]
u.PostMessageW.argtypes=[W.HWND,W.UINT,W.WPARAM,W.LPARAM]
OUT=os.environ.get('OUT','out'); os.makedirs(OUT,exist_ok=True)
CFG=os.path.join(os.environ['APPDATA'],'com.erikgastelum.myanimerank'); SET=os.path.join(CFG,'settings.json')
LOGS=os.path.join(os.environ['LOCALAPPDATA'],'com.erikgastelum.myanimerank')
HERE=os.path.dirname(os.path.abspath(__file__))
sys.stdout.reconfigure(encoding='utf-8',errors='replace')
def inner(h):
    r=W.RECT(); u.GetClientRect(h,C.byref(r)); q=W.POINT(0,0); u.ClientToScreen(h,C.byref(q)); return q.x,q.y,q.x+r.right,q.y+r.bottom
def say(*a): print(*a,flush=True)
def shot(name,box=None):
    im=ImageGrab.grab(box,all_screens=False); im.save(f'{OUT}/{name}.png'); return im
def wins(pid):
    r=[]
    @C.WINFUNCTYPE(W.BOOL,W.HWND,W.LPARAM)
    def cb(h,_):
        p=W.DWORD(); u.GetWindowThreadProcessId(h,C.byref(p))
        if p.value==pid:
            t=C.create_unicode_buffer(200); c=C.create_unicode_buffer(200)
            u.InternalGetWindowText(h,t,200); u.GetClassNameW(h,c,200)
            r.append((h,t.value,c.value,bool(u.IsWindowVisible(h))))
        return True
    u.EnumWindows(cb,0); return r
def rect(h):
    r=W.RECT(); u.GetWindowRect(h,C.byref(r)); return r.left,r.top,r.right,r.bottom
class NII(C.Structure): _fields_=[('cb',W.DWORD),('h',W.HWND),('id',W.UINT),('g',C.c_byte*16)]
class MI(C.Structure): _fields_=[('dx',W.LONG),('dy',W.LONG),('d',W.DWORD),('f',W.DWORD),('t',W.DWORD),('e',C.c_size_t)]
class KI(C.Structure): _fields_=[('vk',W.WORD),('sc',W.WORD),('f',W.DWORD),('t',W.DWORD),('e',C.c_size_t)]
class UU(C.Union): _fields_=[('m',MI),('k',KI)]
class INP(C.Structure): _fields_=[('t',W.DWORD),('u',UU)]
def send(i): 
    if u.SendInput(1,C.byref(i),C.sizeof(INP))!=1: say('SendInput failed',C.get_last_error())
def mouse(f): send(INP(0,UU(m=MI(0,0,0,f,0,0))))
def move(x,y): u.SetCursorPos(int(x),int(y))
def click(x,y,right=False):
    move(x-3,y); time.sleep(.15); move(x,y); time.sleep(.15)
    mouse(8 if right else 2); time.sleep(.06); mouse(16 if right else 4)
def key(vk): send(INP(1,UU(k=KI(vk,0,0,0,0)))); time.sleep(.04); send(INP(1,UU(k=KI(vk,0,2,0,0)))); time.sleep(.12)
class ST(C.Structure): _fields_=[(n,W.WORD) for n in 'y mo dow d h mi s ms'.split()]
_off=0
def shift(sec):
    """moves the machine's own clock"""
    global _off
    t=time.time()+sec; g=time.gmtime(t); s=ST(g.tm_year,g.tm_mon,0,g.tm_mday,g.tm_hour,g.tm_min,g.tm_sec,int(t%1*1000))
    if not k.SetSystemTime(C.byref(s)): say('SetSystemTime failed',C.get_last_error()); return False
    _off+=sec; return True
def unshift():
    global _off
    o=_off
    if o: shift(-o)
def wait(f,t,step=.05):
    e=time.monotonic()+t
    while time.monotonic()<e:
        v=f()
        if v: return v
        time.sleep(step)
    return f()
def configure(**kw):
    os.makedirs(CFG,exist_ok=True); json.dump(kw,open(SET,'w'))
def policy(port):
    # An app run as administrator, as here, only takes this from the registry.
    with winreg.CreateKeyEx(winreg.HKEY_LOCAL_MACHINE,r'SOFTWARE\Policies\Microsoft\Edge\WebView2\AdditionalBrowserArguments',0,winreg.KEY_ALL_ACCESS) as kk:
        if port: winreg.SetValueEx(kk,'myanimerank.exe',0,winreg.REG_SZ,f'--remote-debugging-port={port}')
        else:
            try: winreg.DeleteValue(kk,'myanimerank.exe')
            except FileNotFoundError: pass
class App:
    def __init__(s,exe,cdp=0,db=None):
        s.db=db or os.path.abspath(f'{OUT}/lib-{time.monotonic_ns()}.db')
        if not os.path.exists(s.db): shutil.copy(f'{HERE}/seed.db',s.db)
        env=dict(os.environ,MYANIMERANK_DB=s.db)
        policy(cdp)
        s.p=subprocess.Popen([exe],env=env); s.pid=s.p.pid
    def win(s,title,vis=None):
        for h,t,c,v in wins(s.pid):
            if t==title and c not in('tray_icon_app',) and (vis is None or v==vis): return h
    main=property(lambda s:s.win('MyAnimeRank')); mini=property(lambda s:s.win('MyAnimeRank mini-player')); widget=property(lambda s:s.win('MyAnimeRank widget'))
    def visible(s,h): return bool(h and u.IsWindowVisible(h))
    def tray(s):
        for h,t,c,v in wins(s.pid):
            if c=='tray_icon_app':
                for i in range(0,12):
                    n=NII(); n.cb=C.sizeof(NII); n.h=h; n.id=i; r=W.RECT()
                    if sh.Shell_NotifyIconGetRect(C.byref(n),C.byref(r))==0: return r.left,r.top,r.right,r.bottom
    def answers(s,ms=5000):
        """the main thread takes a message within ms"""
        h=s.main; r=C.c_size_t()
        return bool(h and u.SendMessageTimeoutW(h,0,0,0,0,ms,C.byref(r)))
    def ready(s,boot=7):
        ok=wait(lambda:s.visible(s.main),40); time.sleep(boot); return ok and s.answers()
    def close_main(s):
        u.PostMessageW(s.main,0x10,0,0); return wait(lambda:not s.visible(s.main),6)
    def click_tray(s,right=False):
        r=s.tray()
        if not r: say('no tray rect'); return False
        click((r[0]+r[2])//2,(r[1]+r[3])//2,right); return True
    def kill(s):
        s.p.kill(); s.p.wait(); subprocess.run('taskkill /f /im msedgewebview2.exe',shell=True,capture_output=True); time.sleep(1)
def promote():
    return wait(_promote,20,1)
def _promote():
    """Show every tray icon on the taskbar, as the Settings switch does."""
    n=0
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER,r'Control Panel\NotifyIconSettings') as root:
            i=0
            while True:
                try: name=winreg.EnumKey(root,i)
                except OSError: break
                i+=1
                with winreg.OpenKey(root,name,0,winreg.KEY_ALL_ACCESS) as kk:
                    p=winreg.QueryValueEx(kk,'ExecutablePath')[0]
                    if 'myanimerank' in p.lower() or 'apps' in p.lower(): winreg.SetValueEx(kk,'IsPromoted',0,winreg.REG_DWORD,1); n+=1; say('promoted',p)
    except OSError as e: say('NotifyIconSettings:',e)
    return n
def hexpx(im,x,y): return '#%02x%02x%02x'%im.getpixel((x,y))[:3]
