"""Drive a herdr client in a pty against a remote session and time wheel repaints."""
import fcntl, os, pty, re, select, struct, sys, termios, time

binary, config, target, session = sys.argv[1:5]
COLS, ROWS = 120, 40
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ, HERDR_CONFIG_PATH=config, TERM="xterm-256color")
    env.pop("HERDR_SOCKET_PATH", None); env.pop("HERDR_CLIENT_SOCKET_PATH", None)
    os.execve(binary, [binary, "--remote", target, "--session", session], env)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

class Screen:
    """Just enough VT parsing for herdr's output: cursor moves, text, clears."""
    def __init__(self):
        self.grid = [[" "] * COLS for _ in range(ROWS)]
        self.y = self.x = 0
        self.pending = ""
    def feed(self, data):
        text = self.pending + data.decode("utf-8", "replace")
        self.pending = ""
        i = 0
        while i < len(text):
            c = text[i]
            if c == "\x1b":
                m = re.match(r"\x1b\[([?>]?)([0-9;:]*)([ -/]*)([@-~])", text[i:])
                if m:
                    params, final = m.group(2), m.group(4)
                    if final == "H" and not m.group(1):
                        parts = [int(p) if p else 1 for p in (params.split(";") + ["", ""])[:2]]
                        self.y, self.x = parts[0] - 1, parts[1] - 1
                    elif final == "J" and params == "2":
                        self.grid = [[" "] * COLS for _ in range(ROWS)]
                    i += m.end(); continue
                m = re.match(r"\x1b\][^\x07\x1b]*(\x07|\x1b\\)", text[i:])
                if m:
                    i += m.end(); continue
                if len(text) - i < 64:
                    self.pending = text[i:]; return
                i += 2; continue
            if c in "\r\n":
                i += 1; continue
            if 0 <= self.y < ROWS and 0 <= self.x < COLS:
                self.grid[self.y][self.x] = c
            self.x += 1
            i += 1
    def rows_shown(self):
        found = []
        for line in self.grid:
            found += [int(n) for n in re.findall(r"row(\d{5})", "".join(line))]
        return found

screen = Screen()

def pump(seconds, until=None):
    """Read output for up to `seconds`; return (bytes, seconds until `until` matched)."""
    buf, start, hit = b"", time.monotonic(), None
    while time.monotonic() - start < seconds:
        ready, _, _ = select.select([fd], [], [], 0.005)
        if not ready:
            continue
        try:
            chunk = os.read(fd, 65536)
        except OSError:
            break
        if b"\x1b[c" in chunk or b"\x1b[0c" in chunk:
            os.write(fd, b"\x1b[?62;22c")
        if b"\x1b[16t" in chunk:
            os.write(fd, b"\x1b[6;20;10t")
        buf += chunk
        screen.feed(chunk)
        if until and hit is None and until(buf):
            hit = time.monotonic() - start
            break
    return buf, hit

out, _ = pump(12)
print("attached, bytes:", len(out), file=sys.stderr)
os.write(fd, b"clear; for i in $(seq 1 150); do printf 'row%05d\\n' $i; sleep 0.02; done\r")
pump(8)

def wheel(button):
    os.write(fd, f"\x1b[<{button};80;20M".encode())

def any_output(buf):
    return len(buf) > 0

before = screen.rows_shown()
results = []
for direction, button in (("up", 64), ("down", 65)):
    for step in range(5):
        wheel(button)
        _, latency = pump(2.0, any_output)
        pump(0.6)
        shown = screen.rows_shown()
        results.append((direction, step, latency, (min(shown), max(shown)) if shown else None))
print("before wheel:", (min(before), max(before)) if before else None)
for direction, step, latency, rows in results:
    shown = "no repaint" if latency is None else f"{latency * 1000:7.1f} ms"
    print(f"{direction} {step}: {shown}   rows {rows}")
os.write(fd, b"\x02q")  # ctrl+b q: detach
pump(3)
try:
    os.kill(pid, 15)
except ProcessLookupError:
    pass
