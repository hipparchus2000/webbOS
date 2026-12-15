#!/usr/bin/env python3
"""AI evaluation framework QEMU test (`ai eval`, docs/EVAL.md).

Boots x86_64, logs in, runs the in-kernel eval over the shared
case set (system/knowledge/eval_cases.tsv) against an indexed
store built from the seed corpus, and checks the regression gate
plus headline metrics. Also runs `ai asktoy` (entropy/tool legs)
and `platformtest` so the relevance-floor change in knowledge.rs
cannot silently break the lookup chain.

Usage: python3 tests/ai_eval.py
Prereq: bash build.sh --target x86_64
"""
import os, re, subprocess, sys
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "ai-eval-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM
from entropy_knowledge import login, leg, RESULTS

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")


def run(cmd):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True)


def main():
    os.makedirs(WORK, exist_ok=True)
    run([sys.executable, f"{REPO}/scripts/build-knowledge.py",
         f"{REPO}/system/knowledge/seed.lkb", "-o", WORK])
    img = os.path.join(WORK, "eval.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    for name in ("KNOWLEDG.LKB", "KNOWLEDG.IDX", "KNOWLEDG.CFG"):
        run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
             img, name, os.path.join(WORK, name)])

    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "serial.log"))
    try:
        leg("login", login(vm))

        m = vm.mark()
        ok, _ = vm.cmd("ai eval", wait="eval gate:", timeout=300)
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        mm = re.search(r"eval: (\d+)/(\d+) cases passed", text)
        leg("eval all cases", ok and mm and mm.group(1) == mm.group(2),
            mm.group(0) if mm else "no summary")
        leg("eval gate PASS", "eval gate: PASS" in text)
        for metric in ("retrieval_accuracy 1.0000",
                       "answer_accuracy 1.0000",
                       "hallucination_detection 1.0000",
                       "citation_rate 1.0000"):
            leg(f"eval {metric}", metric in text)
        leg("eval calibration sweep",
            "calibration_best_threshold" in text and "eval sweep" in text)
        leg("eval no FAIL lines", "eval FAIL" not in text)

        # Relevance floor: unknown question must not retrieve.
        m = vm.mark()
        vm.cmd("ai know population of Paris", wait="[ai] know:", timeout=120)
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        leg("unknown query honest dontknow",
            "I don't know" in text, text.strip().splitlines()[-1][:100])

        m = vm.mark()
        ok, _ = vm.cmd("ai asktoy", wait="asktoy done:", timeout=300)
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        mm = re.search(r"asktoy done: (\d+)/(\d+) PASS", text)
        leg("asktoy regression", ok and mm and mm.group(1) == mm.group(2),
            mm.group(0) if mm else "no summary")

        m = vm.mark()
        ok, _ = vm.cmd("platformtest", wait="passed,", timeout=300)
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        mm = re.search(r"\[platformtest\] (\d+) passed, (\d+) failed", text)
        leg("platformtest regression",
            ok and mm and mm.group(2) == "0",
            mm.group(0) if mm else "no summary")
    finally:
        vm.kill()

    failed = [n for n, ok in RESULTS if not ok]
    print("FAIL:", ", ".join(failed)) if failed else print("PASS: ai eval")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
