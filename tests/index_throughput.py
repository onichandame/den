"""Opt-in end-to-end benchmark. Requires Git and an existing release binary."""

import argparse
import hashlib
import json
import os
import sqlite3
import statistics
import subprocess
import tempfile
import time
from pathlib import Path


def benchmark(den, threads, root, idle_seconds=0):
    def run(*args):
        return subprocess.check_output(args, cwd=root, timeout=300)

    run("git", "init", "-q")
    (root / ".gitattributes").write_text("docs/*.md den-knowledge\n")
    docs = root / "docs"
    docs.mkdir()

    def write(index, suffix=""):
        text = (
            f"# 连接超时排查 {index:04d}\n\n配置项 TEST_{index:04d} 默认等待 {100 + index} 毫秒。"
            f"先检查网络连接和服务端日志，再重试读取文件。{suffix}\n"
        )
        (docs / f"{index}.md").write_bytes(text.encode())

    for i in range(370):
        write(i)
    flags = [] if threads == "auto" else ["--threads", threads]
    launched = time.perf_counter()
    worker = subprocess.Popen([den, "daemon", "start", "--foreground"], cwd=root)
    proc = Path("/proc") / str(worker.pid)

    def cpu_seconds():
        if not (proc / "stat").is_file():
            return 0
        fields = (proc / "stat").read_text().rsplit(") ", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")

    def memory_mib(field):
        status = proc / "status"
        if status.is_file():
            for line in status.read_text().splitlines():
                if line.startswith(field + ":"):
                    return round(int(line.split()[1]) / 1024, 2)
        return None

    def search():
        cpu = cpu_seconds()
        start = time.perf_counter()
        output = run(den, "search", "连接超时", *flags, "--json", "-n", "1")
        elapsed = time.perf_counter() - start
        cores = (cpu_seconds() - cpu) / elapsed
        return {
            "ms": round(elapsed * 1000, 2),
            "worker_cores": round(cores, 2) if cores else None,
            "result_sha256": hashlib.sha256(output).hexdigest(),
        }

    try:
        deadline = time.monotonic() + 600
        while subprocess.run([den, "status"], cwd=root, capture_output=True).returncode:
            if worker.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError("worker failed to start")
            time.sleep(0.05)
        startup_ms = round((time.perf_counter() - launched) * 1000, 2)
        ready_mib = memory_mib("VmRSS")
        first = search()
        with sqlite3.connect(root / ".den/index.sqlite") as db:
            counts = db.execute(
                "SELECT count(DISTINCT file_id), count(*), count(DISTINCT source_hash) FROM chunks"
            ).fetchone()
            assert counts == (370, 370, 370), counts
        db.close()
        clean = [search()["ms"] for _ in range(5)]
        edits = []
        for i in range(5):
            write(0, "版本" + str(i))
            edits.append(search()["ms"])
        for i in range(370):
            write(i, "更新")
        bulk = search()
        after_bulk_mib = memory_mib("VmRSS")
        if idle_seconds:
            time.sleep(idle_seconds)
        if worker.poll() is not None:
            raise RuntimeError("worker exited before the idle measurement")
        return dict(
            threads=threads, startup_ms=startup_ms, initial=first, bulk=bulk,
            peak_mib=memory_mib("VmHWM"),
            ready_mib=ready_mib, after_bulk_mib=after_bulk_mib,
            idle_seconds=idle_seconds, idle_mib=memory_mib("VmRSS"),
            unchanged_ms=statistics.median(clean), edit_ms=statistics.median(edits),
        )
    finally:
        if worker.poll() is None:
            try:
                run(den, "daemon", "stop")
                worker.wait(timeout=15)
            finally:
                if worker.poll() is None:
                    worker.kill()
                    worker.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("den", type=Path)
    parser.add_argument("--threads", nargs="+", default=["1", "4", "auto"])
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--idle-seconds", type=int, default=0,
                        help="delay after bulk update before sampling worker RSS on Linux")
    args = parser.parse_args()
    if not 0 <= args.idle_seconds < 1800:
        parser.error("--idle-seconds must be between 0 and 1799")
    for trial in range(args.runs):
        for limit in args.threads:
            with tempfile.TemporaryDirectory(prefix="den-bench-") as temp:
                result = benchmark(args.den.resolve(), limit, Path(temp), args.idle_seconds)
                print(json.dumps(dict(trial=trial + 1, **result)), flush=True)
