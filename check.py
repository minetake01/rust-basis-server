"""Runs what CI runs, except for the proofs and the benchmark: python3 check.py"""
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor

CARGO, PYTHON = 'cargo', sys.executable
# What is in one list waits for what comes before it, as they would for each other's builds.
CHECKS = [
    [[CARGO, 'fmt', '--all', '--', '--check'],
     [CARGO, 'clippy', '-q', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings'],
     [CARGO, 'test', '-q', '--workspace', '--locked']],
    [[PYTHON, 'parity/run.py'], [PYTHON, 'parity/mutate.py']],
]


def check(commands):
    failed = False
    for command in commands:
        start = time.time()
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        failed |= result.returncode != 0
        name = ' '.join(command[1:3])
        print(f'{"FAILED" if result.returncode else "ok    "} {name}, {time.time() - start:.1f} s', flush=True)
        if result.returncode:
            sys.stdout.buffer.write(result.stdout)
            sys.stdout.flush()
    return failed


if __name__ == '__main__':
    with ThreadPoolExecutor() as pool:
        sys.exit(any(list(pool.map(check, CHECKS))))
