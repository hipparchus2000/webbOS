# Ebiroll QEMU fork is NOT vendored in this repo (GPLv2, ~590MB
# clone+build); set EBIROLL_QEMU to a locally built qemu-system-aarch64
# from github.com/ebiroll/qemu-stm32 with the mailbox-alias patch
# described in README.md.
import socket, subprocess, time, os, sys
os.makedirs('shots',exist_ok=True)
for f in ('mon.sock','ser.sock'):
    try: os.unlink(f)
    except FileNotFoundError: pass
p=subprocess.Popen([os.environ.get('EBIROLL_QEMU','./ebiroll-build/qemu-system-aarch64'),'-M','raspi5','-m','1G',
 '-kernel','../../target/pi-pi5/kernel8.img',
 '-serial','unix:ser.sock,server,nowait','-monitor','unix:mon.sock,server,nowait',
 '-display','none','-device','usb-kbd,bus=usb-bus.0','-device','usb-tablet,bus=usb-bus.0'],
 stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
time.sleep(2)
ser=socket.socket(socket.AF_UNIX); ser.connect('ser.sock'); ser.settimeout(0.5)
mon=socket.socket(socket.AF_UNIX); mon.connect('mon.sock'); mon.settimeout(0.5)
log=b''
def drain(t):
    global log
    end=time.time()+t
    while time.time()<end:
        try:
            d=ser.recv(65536)
            if d: log+=d
        except socket.timeout: pass
def shot(name):
    mon.sendall(f'screendump shots/{name}\n'.encode()); time.sleep(1)
    try:
        while True: print(mon.recv(4096).decode(errors='replace'))
    except socket.timeout: pass
drain(15); shot('ebiroll-01-login.ppm')
ser.sendall(b'admin\tadmin\n'); drain(10); shot('ebiroll-02-desktop.ppm')
# mouse move/click dock via monitor (PS/2-style injection into usb-tablet?)
for cmd in ['mouse_move 100 100','mouse_button 1','mouse_button 0']:
    mon.sendall((cmd+'\n').encode()); time.sleep(1)
drain(5); shot('ebiroll-03-after-mouse.ppm')
open('shots/ebiroll-serial.log','wb').write(log)
print(log.decode(errors='replace')[-3000:])
p.terminate()
