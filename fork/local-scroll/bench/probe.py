import fcntl, os, pty, select, struct, sys, termios, time
binary, config = sys.argv[1:3]
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ, HERDR_CONFIG_PATH=config, TERM="xterm-256color")
    os.execve(binary, [binary, "--remote", "st", "--session", "scrolltest"], env)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
start = time.monotonic()
while time.monotonic() - start < 15:
    r, _, _ = select.select([fd], [], [], 0.1)
    if r:
        try:
            chunk = os.read(fd, 65536)
        except OSError as e:
            print(f"{time.monotonic()-start:6.2f} read error {e}"); break
        print(f"{time.monotonic()-start:6.2f} {len(chunk)} {chunk[:160]!r}")
    pid_done, status = os.waitpid(pid, os.WNOHANG)
    if pid_done:
        print(f"{time.monotonic()-start:6.2f} child exited status {status}"); break
