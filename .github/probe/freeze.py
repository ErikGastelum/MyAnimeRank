from lib import *
import platform
# freeze.py <exe> <label> <rounds> <mode: jump|fresh|real>
exe,label,n,mode=sys.argv[1],sys.argv[2],int(sys.argv[3]),sys.argv[4]
say('windows',platform.version(),'tick',k.GetTickCount64()//1000)
def prep():
    a=App(exe); say('prep ready',a.ready(10)); promote(); time.sleep(3); say('tray',a.tray()); shot(f'{label}-prep'); a.kill()
configure(close_to_tray=True); prep()
bad=0
for i in range(1,n+1):
    configure(close_to_tray=True)
    a=App(exe); r=a.ready(); hid=a.close_main()
    if mode=='jump': time.sleep(1); t0=time.time(); shift(20*60); moved=round(time.time()-t0)
    elif mode=='real': t0=time.time(); time.sleep(16*60); moved=round(time.time()-t0)
    else: time.sleep(1); moved=0
    clicked=a.click_tray()
    shown=wait(lambda:a.visible(a.mini),10); time.sleep(3)
    alive=a.answers(8000)
    say(f'{label} {mode} #{i}: ready={bool(r)} hid={hid} away={moved}s clicked={clicked} mini_shown={bool(shown)} main_thread_answers={alive} => {"ok" if alive and shown else "FROZEN" if not alive else "NOT SHOWN"}')
    if not(alive and shown): bad+=1
    if i<=2 or not alive and i<=3: shot(f'{label}-{mode}-{i}')
    if not alive and i==1:
        time.sleep(30); say('   still frozen 30 s later:',not a.answers(5000))
    unshift() if mode=='jump' else None
    a.kill()
say(f'RESULT {label} {mode}: {bad} of {n} bad')
for f in glob.glob(LOGS+'/logs/*')[:3]:
    say('---',f); say(open(f,errors='replace').read()[-1500:])
