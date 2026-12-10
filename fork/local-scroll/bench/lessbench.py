"""Drive less --mouse in a remote herdr session; time each wheel tick's first repaint."""
import fcntl, os, pty, select, struct, sys, termios, time
binary, session = sys.argv[1:3]
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ, TERM="xterm-256color",
               HERDR_LOG="herdr=info,herdr::client::shell::app_scroll=debug,herdr::client::shell::local_scroll=debug")
    os.execve(binary, [binary, "--remote", "st", "--session", session], env)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))

def pump(seconds, first_output=False):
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
        if first_output and chunk:
            return time.monotonic() - start
    return None

pump(20)
os.write(fd, b"clear; seq -f 'row%05g' 1 3000 | less --mouse\r")
pump(4)
for label, button in (("up", 64), ("down", 65), ("up again", 64)):
    times = []
    for _ in range(10):
        pump(0.08)
        os.write(fd, f"\x1b[<{button};80;20M".encode())
        t = pump(1.5, first_output=True)
        times.append("   - " if t is None else f"{t*1000:5.0f}")
    print(f"{label:9}", " ".join(times), "ms")
    pump(1.0)
os.write(fd, b"q")
pump(1)
os.write(fd, b"\x02q")
pump(2)
try:
    os.kill(pid, 15)
except ProcessLookupError:
    pass
