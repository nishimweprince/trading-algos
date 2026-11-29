"""Keep long-running recorders' memory flat.

httpx Responses form reference cycles (Response <-> BoundAsyncStream). On Python 3.14 these
cycles reach the old generation, which is fully collected rarely, so every polled response
body stayed resident: the SX tape pages (~100 KB every 1.5 s) in the probe, Kalshi and
Matchbook pages in the venues service. Found 2026-11-29 after the M0 probe was OOM-killed at
its 2 GB cgroup cap after 16.6 h: 652 dead Responses held 163 MB after 30 minutes, and one
gc.collect() freed all of them in 63 ms. A full collection every 30 s keeps RSS flat.

After that fix the Python heap stayed flat but RSS still rose ~3.5 MB/min: glibc kept
the freed memory (response bodies and WebSocket frames are malloc'd, not pymalloc'd).
One malloc_trim(0) took the probe from 225 MB to 109 MB (2026-11-29), so the same tick
also returns free heap pages to the OS.
"""

from __future__ import annotations

import asyncio
import ctypes
import gc
import os
import time

_PAGE = os.sysconf("SC_PAGE_SIZE") if hasattr(os, "sysconf") else 4096


try:
    _TRIM = ctypes.CDLL("libc.so.6").malloc_trim  # glibc only
except (OSError, AttributeError):
    _TRIM = None


def rss_mb() -> float | None:
    """Current resident set size (Linux /proc), else None."""
    try:
        with open("/proc/self/statm") as f:
            return int(f.read().split()[1]) * _PAGE / 1e6
    except (OSError, ValueError, IndexError):
        return None


async def collect_forever(stats: dict, every_s: float = 30.0) -> None:
    """Run a full gc.collect() every `every_s` seconds; record the cost in `stats`."""
    while True:
        await asyncio.sleep(every_s)
        t = time.perf_counter()
        freed = gc.collect()
        if _TRIM is not None:
            _TRIM(0)
        stats["gc_ms"] = round((time.perf_counter() - t) * 1000, 1)
        stats["gc_freed"] = freed
        stats["rss_mb"] = rss_mb()
