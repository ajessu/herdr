"""Attach to a session with prior history and slow ongoing output; time up/down/up wheel steps."""
import fcntl, os, pty, select, struct, sys, termios, time
binary, config, session, phase = sys.argv[1:5]
COLS, ROWS = 120, 40
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ, HERDR_CONFIG_PATH=config, TERM="xterm-256color",
               HERDR_LOG="herdr=info,herdr::client::shell::local_scroll=debug")
    os.execve(binary, [binary, "--remote", "st", "--session", session], env)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

def pump(seconds, stop_on_output=False):
    start = time.monotonic()
    while time.monotonic() - start < seconds:
        r, _, _ = select.select([fd], [], [], 0.002)
        if not r:
            continue
        try:
            chunk = os.read(fd, 65536)
        except OSError:
            return None
        if b"\x1b[c" in chunk:
            os.write(fd, b"\x1b[?62;22c")
        if stop_on_output and chunk:
            return time.monotonic() - start
    return None

pump(25 if phase == "seed" else 6)
if phase == "seed":
    os.write(fd, b"clear; seq -f 'old%05g' 1 300; while true; do date +live-%T; sleep 0.4; done\r")
    pump(4)
else:
    for label, button, steps in (("up", 64, 8), ("down", 65, 8), ("up again", 64, 8)):
        times = []
        for _ in range(steps):
            pump(0.05)  # drain live output
            os.write(fd, f"\x1b[<{button};80;20M".encode())
            t = pump(1.5, stop_on_output=True)
            times.append("  -  " if t is None else f"{t*1000:5.0f}")
            pump(0.25)
        print(f"{label:9}", " ".join(times), "ms")
os.write(fd, b"\x02q")
pump(2)
try:
    os.kill(pid, 15)
except ProcessLookupError:
    pass
