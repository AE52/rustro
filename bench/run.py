#!/usr/bin/env python3
"""Measures Rustro's server: memory with 0, 1 and 10 shells, time until it answers, and how fast it takes output.

    cargo build --release -p rustro && bench/run.py [path of rustro]

It uses a server and a folder of its own; one that runs already is left alone. Needs Python 3 and git, on macOS or Linux.
"""
import json, os, platform, shutil, statistics, subprocess, sys, tempfile, time

program = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/release/rustro")
MB = 1024 * 1024


def memory(pid):
    """What the process has for itself: the footprint on macOS (as in Activity Monitor), PSS on Linux."""
    if platform.system() == "Darwin":
        out = subprocess.run(["footprint", "-f", "bytes", str(pid)], capture_output=True, text=True).stdout
        line = next(l for l in out.splitlines() if "Footprint:" in l)
        return int(line.split("Footprint:")[1].split()[0]) / MB
    with open(f"/proc/{pid}/smaps_rollup") as f:
        return next(int(l.split()[1]) for l in f if l.startswith("Pss:")) / 1024


class Server:
    def __init__(self, folder):
        self.folder = folder
        self.env = {**os.environ, "RUSTRO_HOME": os.path.join(folder, "home"), "SHELL": "/bin/sh"}
        began = time.perf_counter()
        self.process = subprocess.Popen([program, "server"], env=self.env, stderr=subprocess.DEVNULL)
        while not os.path.exists(os.path.join(folder, "home", "socket")):
            time.sleep(0.001)
        self.call("list")
        self.ready = (time.perf_counter() - began) * 1000

    def call(self, *args):
        return subprocess.run([program, *args], env=self.env, check=True, capture_output=True, text=True).stdout.strip()

    def start(self, repo):
        return self.call("start", repo, "shell")

    def until(self, session, text):
        while text not in self.call("show", session):
            time.sleep(0.02)

    def stop(self):
        self.call("shutdown")
        self.process.wait(10)


def main():
    folder = tempfile.mkdtemp(prefix="rustro-bench-")
    repo = os.path.join(folder, "repo")
    try:
        subprocess.run(["git", "init", "-q", repo], check=True)
        starts = []
        for i in range(10):
            s = Server(os.path.join(folder, f"start{i}"))
            starts.append(s.ready)
            s.stop()

        s = Server(folder)
        s.call("project", "add", repo)
        used = {}
        sessions = []
        for count in (0, 1, 10):
            while len(sessions) < count:
                sessions.append(s.start(repo))
            time.sleep(2)
            used[count] = memory(s.process.pid)

        big = os.path.join(repo, "big.txt")
        with open(big, "w") as f:
            for i in range(700_000):
                f.write(f"{i:07} \033[3{i % 8}msome text with a color\033[0m and a few more words to fill it\n")
        size = os.path.getsize(big) / MB
        speeds = []
        for i in range(5):
            began = time.perf_counter()
            s.call("send", sessions[0], f"cat big.txt; echo end-$(({i}+100))")
            s.until(sessions[0], f"end-{i + 100}")
            speeds.append(size / (time.perf_counter() - began))
        time.sleep(1)
        after = memory(s.process.pid)
        s.stop()
    finally:
        shutil.rmtree(folder, ignore_errors=True)

    print(json.dumps({
        "machine": f"{platform.system()} {platform.release()} {platform.machine()}",
        "program size, MB": round(os.path.getsize(program) / MB, 1),
        "ready after, ms (median of 10)": round(statistics.median(starts), 1),
        **{f"memory with {n} shells, MB": round(m, 1) for n, m in used.items()},
        "output taken, MB/s (median of 5)": round(statistics.median(speeds)),
        f"memory after {5 * size:.0f} MB of output, MB": round(after, 1),
    }, indent=2))


if __name__ == "__main__":
    main()
