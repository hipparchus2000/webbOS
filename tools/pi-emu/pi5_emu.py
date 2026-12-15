#!/usr/bin/env python3
"""Lean-and-mean LenaOS Pi 5 emulator.

Unicorn Engine (ARM64 TCG core) + hand-written device models for only
what the LenaOS Pi kernel touches:
  - BCM2712 PL011 UART0      0x107D001000  (serial console + keyboard in)
  - VideoCore mailbox        0x107C013880  (property tags -> framebuffer)
  - BCM system timer         0x107C003000  (1 MHz, accelerated)
  - GIC-400                  0x107FFF9000  (register stub, no IRQ delivery)
  - SDHCI                    0x1000FFF000  (no card inserted)
  - RP1 window               0x1F00000000  (reads 0 / writes ignored)
Input: PL011 serial keyboard; on the desktop, xterm SGR mouse reports
(sgr_click) inject absolute mouse via the kernel's serial-desktop path.
SD: SDHCI PIO card model (CMD17/24), FAT mount verified, writes flush
back to the image on exit. Clock: BCM systimer at time_scale, so the
uptime-derived desktop clock visibly advances.
Network: NONE, deliberately — the Pi kernel cannot use a stub device:
aarch64 PCI config reads are hardcoded 0xFFFFFFFF (virtio-net
unreachable), and its only Pi NICs are USB-Ethernet (SMSC95xx via DWC2
on Pi 3, CDC-ECM via xHCI) with no USB host model here. DHCP/DNS/HTTP
on Pi need a DWC2/xHCI host model + USB NIC, or Ebiroll/QEMU raspi.
Framebuffer is allocated in guest RAM by the mailbox model; screenshot
dumps it as PNG. No QEMU fork, no firmware: kernel8.img (bootloader +
staged kernel ELF) is loaded at 0x80000 exactly as Pi firmware would,
x0 = a minimal DTB we synthesise (memory node only).
"""
import argparse, struct, sys, time
from collections import deque
from unicorn import Uc, UC_ARCH_ARM64, UC_MODE_ARM, UC_HOOK_MEM_READ, UC_HOOK_MEM_WRITE, UC_HOOK_MEM_INVALID, UC_HOOK_INTR, UC_HOOK_CODE, UcError
from unicorn.arm64_const import UC_ARM64_REG_PC, UC_ARM64_REG_SP, UC_ARM64_REG_X0
import unicorn.arm64_const as A64

RAM_SIZE = 0x4000_0000          # 1 GiB, matches bootloader fallback
PERIPH = 0x107C_0000_00; PERIPH_SIZE = 0x0400_0000
RP1 = 0x1F00_0000_00;    RP1_SIZE = 0x0400_0000
UART = 0x107D_0010_00
MAILBOX = 0x107C_0138_80
SYSTIMER = 0x107C_0030_00
GIC_DIST = 0x107F_FF90_00; GIC_CPU = 0x107F_FFA0_00
SDHCI = 0x1000_FFF0_00
FB_ADDR = 0x3C00_0000           # inside RAM, clear of heap (<=256MiB) & kernel
BOARDS = {
 "pi5": dict(ram=0x40000000, periph=(0x107C000000,0x4000000), extra=(0x1F00000000,0x4000000), extra2=(0x1000000000,0x2000000),
             uart=0x107D001000, mailbox=0x107C013880, systimer=0x107C003000, sdhci=0x1000FFF000),
 "pi4": dict(ram=0x40000000, periph=(0xFE000000,0x2000000), extra=(0xFF800000,0x800000),
             uart=0xFE201000, mailbox=0xFE00B880, systimer=0xFE003000, sdhci=0xFE340000),
 "pi3": dict(ram=0x3F000000, periph=(0x3F000000,0x1000000), extra=(0x40000000,0x1000000),
             uart=0x3F201000, mailbox=0x3F00B880, systimer=0x3F003000, sdhci=0x3F300000),
}
LOAD_ADDR = 0x80000
DTB_ADDR = 0x40000

def sgr_mouse(x, y, press=True, button=0):
    """xterm SGR mouse report; LenaOS serial-desktop input parses
    ESC[<b;x;yM (press) / m (release) as absolute mouse. button 0=left,
    32=move-with-button-held semantics vary; plain move = press-less
    report is not parsed, so move via a press at the target."""
    return f"\x1b[<{button};{x};{y}{'M' if press else 'm'}".encode()

def sgr_click(x, y):
    return sgr_mouse(x, y, True) + sgr_mouse(x, y, False)

def make_dtb(mem_size=RAM_SIZE):
    # Minimal FDT: root { #address-cells=2 #size-cells=2; memory@0 { reg } }
    strings = b"#address-cells\x00#size-cells\x00reg\x00device_type\x00"
    def off(s): return strings.index(s.encode())
    def prop(name, val):
        return struct.pack(">III", 3, len(val), off(name)) + val + b"\x00" * (-len(val) % 4)
    def node(name, body):
        n = name.encode() + b"\x00"
        return struct.pack(">I", 1) + n + b"\x00" * (-len(n) % 4) + body + struct.pack(">I", 2)
    mem = node("memory@0", prop("device_type", b"memory\x00") +
               prop("reg", struct.pack(">QQ", 0, mem_size)))
    root = node("", prop("#address-cells", struct.pack(">I", 2)) +
                prop("#size-cells", struct.pack(">I", 2)) + mem)
    struct_block = root + struct.pack(">I", 9)
    hdr_size = 40
    total = hdr_size + len(struct_block) + len(strings)
    hdr = struct.pack(">10I", 0xD00DFEED, total, hdr_size,
                      hdr_size + len(struct_block), hdr_size, 17, 16, 0,
                      len(strings), len(struct_block))
    return hdr + struct_block + strings

class Pi5:
    def __init__(self, image, time_scale=50.0, keys=b"", verbose_mmio=False, board='pi5', sd_image=None):
        self.uc = Uc(UC_ARCH_ARM64, UC_MODE_ARM)
        self.time_scale = time_scale
        self.t0 = time.monotonic()
        self.uart_out = bytearray()
        self.keys = deque(keys)
        self.verbose = verbose_mmio
        self.mmio_log = {}
        self.regs = {}          # generic MMIO register store
        self.mbox_reply = deque()
        self.sd = None; self.sd_path = sd_image; self.sd_dirty = False
        self.sd_regs={}; self.sd_resp=[0,0,0,0]; self.sd_int=0; self.sd_buf=b''; self.sd_pos=0; self.sd_write=None; self.sd_app=False
        self.fb = {"w": 0, "h": 0, "depth": 32, "pitch": 0, "addr": 0, "size": 0}
        self.instr_budget_note = None
        self.fault = None
        uc = self.uc
        if sd_image: self.sd = bytearray(open(sd_image,'rb').read())
        b = BOARDS[board]; self.b = b; self.board = board
        uc.mem_map(0, b["ram"])
        uc.mem_map(*b["periph"])
        if not (b["periph"][0] <= b["extra"][0] < b["periph"][0] + b["periph"][1]):
            uc.mem_map(*b["extra"])
        if b.get("extra2"):
            uc.mem_map(*b["extra2"])
        with open(image, "rb") as f:
            data = f.read()
        uc.mem_write(LOAD_ADDR, data)
        uc.mem_write(DTB_ADDR, make_dtb(b['ram']))
        uc.reg_write(UC_ARM64_REG_X0, DTB_ADDR)
        uc.reg_write(UC_ARM64_REG_SP, LOAD_ADDR)
        wins=[b['periph'],b['extra']]+([b['extra2']] if b.get('extra2') else [])
        lo=min(w[0] for w in wins); hi=max(w[0]+w[1] for w in wins)
        uc.hook_add(UC_HOOK_MEM_READ, self._read, begin=lo, end=hi)
        uc.hook_add(UC_HOOK_MEM_WRITE, self._write, begin=lo, end=hi)
        uc.hook_add(UC_HOOK_MEM_INVALID, self._invalid)
        uc.hook_add(UC_HOOK_INTR, self._intr)
        self._install_sctlr_guard(image)
        self.timer_ticks_addr = self._find_timer_ticks(image)

    def _install_sctlr_guard(self, image):
        """Unicorn does no EL1 MMU translation. LenaOS identity-maps, so
        clearing SCTLR_EL1.M/C/I on every `msr sctlr_el1, xN` is safe and
        keeps execution on the flat physical map. Find those PCs by
        scanning the staged kernel ELF inside kernel8.img."""
        import struct as _s
        data = open(image, "rb").read()
        elf = data.find(b"\x7fELF")
        pcs = []
        if elf >= 0:
            phoff = _s.unpack("<Q", data[elf+32:elf+40])[0]
            phentsize, phnum = _s.unpack("<HH", data[elf+54:elf+58])
            for i in range(phnum):
                p = data[elf+phoff+i*phentsize: elf+phoff+(i+1)*phentsize]
                typ, flags, off, vaddr, paddr, filesz = _s.unpack("<IIQQQQ", p[:40])
                if typ != 1:
                    continue
                seg = data[elf+off:elf+off+filesz]
                for j in range(0, len(seg) - 3, 4):
                    w = _s.unpack("<I", seg[j:j+4])[0]
                    if w & ~0x1F == 0xD5181000:   # msr sctlr_el1, xN
                        pcs.append(paddr + j)
        for pc in pcs:
            self.uc.hook_add(UC_HOOK_CODE, self._sctlr_guard, begin=pc, end=pc)
        print(f"[emu] sctlr guard at {[hex(p) for p in pcs]}", file=sys.stderr)

    def _sctlr_guard(self, uc, address, size, _):
        w = struct.unpack("<I", uc.mem_read(address, 4))[0]
        rt = w & 0x1F
        if rt < 31:
            reg = getattr(A64, f"UC_ARM64_REG_X{rt}")
            uc.reg_write(reg, uc.reg_read(reg) & ~0x1005)  # clear M, C, I

    def _find_timer_ticks(self, image):
        """Address of the kernel's TIMER_TICKS static (ms since boot,
        bumped by the timer IRQ on real hardware). No IRQ delivery
        here, so the host advances it between slices at time_scale —
        that is what makes the uptime-derived desktop clock move.
        Found via the staged kernel ELF symbol table in kernel8.img."""
        import struct as _s
        data = open(image, "rb").read()
        elf = data.find(b"\x7fELF")
        if elf < 0:
            return None
        shoff = _s.unpack("<Q", data[elf+40:elf+48])[0]
        shentsize, shnum = _s.unpack("<HH", data[elf+58:elf+62])
        secs = []
        for i in range(shnum):
            p = data[elf+shoff+i*shentsize: elf+shoff+(i+1)*shentsize]
            if len(p) < 64:
                break
            name, typ = _s.unpack("<II", p[:8])
            addr, off, size = _s.unpack("<QQQ", p[16:40])
            link = _s.unpack("<I", p[40:44])[0]; entsize = _s.unpack("<Q", p[56:64])[0]
            secs.append((typ, addr, off, size, link, entsize))
        for typ, addr, off, size, link, entsize in secs:
            if typ != 2 or not entsize:      # SHT_SYMTAB
                continue
            strsec = secs[link]
            strs = data[elf+strsec[2]:elf+strsec[2]+strsec[3]]
            for j in range(0, size, entsize):
                p = data[elf+off+j:elf+off+j+entsize]
                noff = _s.unpack("<I", p[:4])[0]
                value = _s.unpack("<Q", p[8:16])[0]
                end = strs.find(b"\x00", noff)
                if b"TIMER_TICKS" in strs[noff:end]:
                    print(f"[emu] TIMER_TICKS at 0x{value:x}", file=sys.stderr)
                    return value
        print("[emu] TIMER_TICKS symbol not found; clock will not advance",
              file=sys.stderr)
        return None

    def now_us(self):
        return int((time.monotonic() - self.t0) * 1e6 * self.time_scale)

    # --- mailbox property interface -------------------------------------
    def mbox_call(self, bus_addr):
        phys = bus_addr & 0x3FFF_FFFF
        size = struct.unpack("<I", self.uc.mem_read(phys, 4))[0]
        if size < 12 or size > 4096:
            return
        buf = bytearray(self.uc.mem_read(phys, size))
        words = list(struct.unpack(f"<{size//4}I", buf[:size - size % 4]))
        i = 2
        while i + 2 < len(words):
            tag, vlen = words[i], words[i + 1]
            if tag == 0:
                break
            vals = words[i + 3:i + 3 + vlen // 4]
            self.mbox_tag(tag, vals, words, i)
            words[i + 2] = 0x8000_0000 | vlen
            i += 3 + vlen // 4
        words[1] = 0x8000_0000
        self.uc.mem_write(phys, struct.pack(f"<{len(words)}I", *words))

    def mbox_tag(self, tag, vals, words, i):
        fb = self.fb
        def put(*v):
            for j, x in enumerate(v):
                words[i + 3 + j] = x & 0xFFFF_FFFF
        if tag == 0x00048003:   # set physical size
            fb["w"], fb["h"] = vals[0], vals[1]; put(fb["w"], fb["h"])
        elif tag == 0x00048004: # set virtual size
            put(vals[0], vals[1])
        elif tag == 0x00048005: # set depth
            fb["depth"] = vals[0]; put(fb["depth"])
        elif tag == 0x00048006: # set pixel order
            put(vals[0])
        elif tag == 0x00048007: # set alpha mode
            put(vals[0])
        elif tag == 0x00040001: # allocate framebuffer
            fb["pitch"] = fb["w"] * (fb["depth"] // 8)
            fb["size"] = fb["pitch"] * fb["h"]
            fb["addr"] = FB_ADDR
            put(fb["addr"] | 0xC000_0000, fb["size"])
        elif tag == 0x00040008: # get pitch
            put(fb["pitch"])
        elif tag == 0x00040003: put(fb["w"], fb["h"])
        elif tag == 0x00040005: put(fb["depth"])
        elif tag == 0x00010005: put(0, RAM_SIZE)          # ARM memory
        elif tag == 0x00010006: put(0x3E00_0000, 0x0200_0000)  # VC memory
        elif tag == 0x00010002: put(0xC04170)            # board revision (Pi5-ish)
        elif tag == 0x00010001: put(0)                   # board model
        else:
            put(*([0] * max(1, len(vals))))

    # --- MMIO ------------------------------------------------------------
    def _log(self, addr, write):
        if self.verbose:
            k = (addr & ~0xFFF, write)
            self.mmio_log[k] = self.mmio_log.get(k, 0) + 1

    def _read(self, uc, access, address, size, value, _):
        self._log(address, False)
        v = None
        if self.b['uart'] <= address < self.b['uart'] + 0x1000:
            off = address - self.b['uart']
            if off == 0x00:      # DR
                v = self.keys.popleft() if self.keys else 0
            elif off == 0x18:    # FR: TXFE set, RXFE set iff no keys
                v = 0x80 | (0 if self.keys else 0x10)
            elif off in (0xFE0, 0xFE4, 0xFE8, 0xFEC):
                v = [0x11, 0x10, 0x34, 0xB1][(off - 0xFE0) // 4]  # PL011 ID
            else:
                v = self.regs.get(address, 0)
        elif self.b['mailbox'] <= address < self.b['mailbox'] + 0x100:
            off = address - self.b['mailbox']
            if off == 0x00:      # READ
                v = self.mbox_reply.popleft() if self.mbox_reply else 0
            elif off == 0x18:    # STATUS: empty iff no reply queued
                v = 0x4000_0000 if not self.mbox_reply else 0
            else:
                v = 0
        elif self.b['systimer'] <= address < self.b['systimer'] + 0x100:
            off = address - self.b['systimer']
            now = self.now_us()
            v = {0x00: 0, 0x04: now & 0xFFFF_FFFF, 0x08: (now >> 32) & 0xFFFF_FFFF}.get(off, 0)
        elif self.b['sdhci'] <= address < self.b['sdhci'] + 0x1000:
            v = self.sd_read(address - self.b['sdhci'])
        else:
            v = self.regs.get(address, 0)
        if v is not None:
            uc.mem_write(address, v.to_bytes(8, "little")[:max(size, 4)] if size <= 4 else v.to_bytes(8, "little"))

    def _write(self, uc, access, address, size, value, _):
        self._log(address, True)
        if self.b['uart'] <= address < self.b['uart'] + 0x1000:
            if address - self.b['uart'] == 0x00:
                self.uart_out.append(value & 0xFF)
                sys.stdout.write(chr(value & 0xFF)); sys.stdout.flush()
                return
        elif self.b['mailbox'] <= address < self.b['mailbox'] + 0x100:
            if address - self.b['mailbox'] == 0x20:   # WRITE
                chan = value & 0xF
                self.mbox_call(value & ~0xF)
                self.mbox_reply.append(value)
                return
        if self.b['sdhci'] <= address < self.b['sdhci'] + 0x1000:
            self.sd_write_reg(address - self.b['sdhci'], value, size); return
        self.regs[address] = value

    # --- SDHCI + SD card (PIO, single block) ---
    def sd_read(self, off):
        if self.sd is None:
            return 0
        if off == 0x24:  # PRESENT_STATE
            v = (1<<16)|(1<<17)
            if self.sd_write is not None: v |= 1<<10   # space available
            if self.sd_pos < len(self.sd_buf): v |= 1<<11  # data available
            return v
        if off == 0x40: return 50 << 8          # CAPABILITIES base clock 50MHz
        if off == 0x30: return self.sd_int
        if 0x10 <= off < 0x20: return self.sd_resp[(off-0x10)//4]
        if off == 0x20:  # BUFFER_DATA_PORT
            if self.sd_pos + 4 <= len(self.sd_buf):
                w = struct.unpack("<I", self.sd_buf[self.sd_pos:self.sd_pos+4])[0]
                self.sd_pos += 4
                if self.sd_pos >= len(self.sd_buf): self.sd_int |= 2
                return w
            return 0
        if off == 0x2C: return self.sd_regs.get(off,0) | 0x2  # clock stable
        if off == 0x2F: return 0                # reset done
        return self.sd_regs.get(off, 0)

    def sd_write_reg(self, off, value, size):
        if self.sd is None:
            return
        # byte/16-bit writes land in 32-bit reg slots keyed by offset
        self.sd_regs[off] = value
        if off == 0x30: self.sd_int &= ~value; return
        if off == 0x20 and self.sd_write is not None:
            self.sd_write += struct.pack("<I", value & 0xFFFFFFFF)
            if len(self.sd_write) >= 512:
                blk = self.sd_write_blk
                self.sd[blk*512:blk*512+512] = self.sd_write[:512]
                self.sd_dirty = True
                self.sd_write = None; self.sd_int |= 2
            return
        if off == 0x0E:  # COMMAND
            cmd = (value >> 8) & 0x3F
            arg = self.sd_regs.get(0x08, 0)
            self.sd_command(cmd, arg)

    def sd_command(self, cmd, arg):
        self.sd_int |= 1  # CMD_COMPLETE
        resp = 0
        if cmd == 8: resp = 0x1AA
        elif cmd == 55: self.sd_app = True; resp = 0x100
        elif cmd == 41 and self.sd_app: resp = 0xC0FF8000; self.sd_app = False
        elif cmd == 3: resp = 0x00010000  # RCA=1
        elif cmd in (2, 9):
            # 136-bit response, CRC-stripped shift as QEMU presents it:
            # build CSD v2: structure=1 at [127:126], C_SIZE at [69:48]
            blocks = len(self.sd)//512
            c_size = max(0, blocks//1024 - 1)
            csd = (1 << 126) | (c_size << 48) | (9 << 80)
            words = [(csd >> 96) & 0xFFFFFFFF, (csd >> 64) & 0xFFFFFFFF,
                     (csd >> 32) & 0xFFFFFFFF, csd & 0xFFFFFFFF]
            # driver reconstructs: resp136[i]=(r[i]<<8)|top(r[i+1]); invert
            r = [0,0,0,0]
            r[3] = words[3] >> 8
            for i in (2,1,0):
                r[i] = (words[i] >> 8) | ((words[i+1] & 0xFF) << 24) if i < 3 else words[i] >> 8
            # RESPONSE regs read order in driver: [ +0xC, +0x8, +0x4, +0 ] = r[0..3]
            self.sd_resp = [r[3], r[2], r[1], r[0]]
            return
        elif cmd == 17:
            self.sd_buf = bytes(self.sd[arg*512:arg*512+512]); self.sd_pos = 0
        elif cmd == 24:
            self.sd_write = bytearray(); self.sd_write_blk = arg
        self.sd_resp = [resp,0,0,0]

    def _invalid(self, uc, access, address, size, value, _):
        print(f"\n[emu] invalid mem access {access} addr=0x{address:x} size={size} pc=0x{uc.reg_read(UC_ARM64_REG_PC):x}", file=sys.stderr)
        return False

    def _intr(self, uc, intno, _):
        print(f"\n[emu] interrupt/exception {intno} pc=0x{uc.reg_read(UC_ARM64_REG_PC):x}", file=sys.stderr)

    def run(self, seconds=30, script=None):
        # script: list of (t_seconds, action) action=('keys',bytes)|('shot',path)
        start = time.monotonic(); deadline = start + seconds
        script = sorted(script or [])
        pc = LOAD_ADDR
        try:
            while time.monotonic() < deadline:
                while script and time.monotonic() - start >= script[0][0]:
                    _, (kind, arg) = script.pop(0)
                    if kind == 'keys': self.keys.extend(arg)
                    elif kind == 'shot': self.screenshot(arg)
                # Count-only slices: a Unicorn timeout slice can replay
                # the last instruction, double-consuming an SDHCI
                # FIFO word and corrupting long PIO reads (FAT mount
                # IoError, 15 Dec 2026 investigation).
                if self.timer_ticks_addr:
                    ms = int((time.monotonic() - self.t0) * 1000 * self.time_scale)
                    try:
                        self.uc.mem_write(self.timer_ticks_addr,
                                          ms.to_bytes(8, "little"))
                    except UcError:
                        pass
                self.uc.emu_start(pc, 0xFFFF_FFFF_FFFF_FFFF, timeout=0, count=20_000_000)
                pc = self.uc.reg_read(UC_ARM64_REG_PC)
        except UcError as e:
            self.fault = f"{e} pc=0x{self.uc.reg_read(UC_ARM64_REG_PC):x}"
            print(f"\n[emu] UcError {self.fault}", file=sys.stderr)

    def flush_sd(self):
        """Write SD block writes back to the image file (persistence
        across runs). No-op if the guest never wrote."""
        if self.sd is not None and self.sd_path and self.sd_dirty:
            with open(self.sd_path, "wb") as f:
                f.write(self.sd)
            self.sd_dirty = False
            print(f"[emu] SD writeback flushed to {self.sd_path}")
            return True
        return False

    def screenshot(self, path):
        fb = self.fb
        if not fb["addr"] or not fb["w"]:
            print("[emu] no framebuffer allocated", file=sys.stderr); return False
        raw = bytes(self.uc.mem_read(fb["addr"], fb["pitch"] * fb["h"]))
        from PIL import Image
        img = Image.frombytes("RGBA", (fb["w"], fb["h"]), raw, "raw", "BGRA", fb["pitch"])
        img.convert("RGB").save(path)
        print(f"[emu] screenshot {path} {fb['w']}x{fb['h']}")
        return True

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--image", default="../../target/pi-pi5/kernel8.img")
    ap.add_argument("--seconds", type=float, default=30)
    ap.add_argument("--time-scale", type=float, default=50)
    ap.add_argument("--keys", default="", help="scripted serial keyboard input, \\n escapes ok")
    ap.add_argument("--screenshot", default="pi5-screenshot.png")
    ap.add_argument("--log", default="pi5-serial.log")
    ap.add_argument("--board", default="pi5", choices=list(BOARDS))
    ap.add_argument("--sd", default=None)
    a = ap.parse_args()
    keys = a.keys.encode().decode("unicode_escape").encode()
    emu = Pi5(a.image, time_scale=a.time_scale, keys=keys, board=a.board, sd_image=a.sd)
    emu.run(seconds=a.seconds)
    emu.flush_sd()
    with open(a.log, "wb") as f:
        f.write(emu.uart_out)
    emu.screenshot(a.screenshot)

if __name__ == "__main__":
    main()
