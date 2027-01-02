"""Measures this server against the official one, see README.md next to this file.

  python3 bench/run.py                    All scenarios, five times each, and the capacity.
  python3 bench/run.py --only=party,rush  Some scenarios. `crowd-N` is an event with N people.
  python3 bench/run.py --quick            Once and briefly: shows that it works, and nothing else.
  python3 bench/run.py --same             The official server against itself: what is found is noise.
  python3 bench/run.py --report=FILE      Writes the report of an earlier run anew.
  python3 bench/run.py --check            Checks the instruments and the arithmetic.

  --repetitions=5  --seconds=30  --warm-up=20   Of each measurement.
  --no-capacity  --max-players=1000             The search for the largest event a server can host.
  --remote=NAME  --host=ADDRESS                 The servers run on another machine with Linux, called NAME by
                                                ssh. Needs Docker here, to build for it.
  --port=24296                                  The UDP port there, which its firewall must let through.
  --server-cpus=0,1  --crowd-cpus=2,3           Otherwise each gets half of the cores.
  --set=NAME=VALUE                              A setting of config.xml for both servers.
  --name=NAME                                   Of the files in bench/results.

Needs what parity/run.py needs: Rust, the .NET 10 SDK and the official server.
"""
import io
import json
import math
import os
import platform
import shutil
import socket
import statistics
import subprocess
import sys
import tarfile
import time

BENCH = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.dirname(BENCH)
BENCH_DLL = os.path.join(BENCH, 'bin', 'Release', 'net10.0', 'Bench.dll')
sys.path.insert(0, os.path.join(SOURCE, 'parity'))
import run as parity  # noqa: E402

SCENARIOS = {
    'idle': 'nobody there',
    'friends': '8 people in two groups',
    'hangout': '30 people in groups of five',
    'party': '80 people close together, who all cheer now and then',
    'event': '250 people spread over a large place',
    'rush': '250 people who all connect at once, as after a restart',
}
NAMES = {'rust': 'Rust', 'official': 'Official'}

# What people would notice. A server that does not achieve this is too slow for the scenario, and
# what it costs is then no longer comparable: who does half the work needs less for it.
LIMITS = [
    ('voice that arrives', lambda r: get(r, 'voice.share'), 99, None, '%'),
    ('voice delay, 99th percentile', lambda r: get(r, 'voice.delay.p99'), None, 100, 'ms'),
    ('object updates that arrive', lambda r: get(r, 'objects.share'), 99, None, '%'),
    ('chat that arrives', lambda r: get(r, 'chat.share'), 100, None, '%'),
    ('poses of people nearby', lambda r: pose_share(r, 0), 75, None, '% of what the settings promise'),
    ('age of poses nearby, 95th percentile', lambda r: get(r, 'near_age.p95'), None, 250, 'ms'),
    ('login, 99th percentile', lambda r: get(r, 'login.p99'), None, 5000, 'ms'),
    ('people still not in after 5 s', lambda r: r['waiting'], None, 0, ''),
    ('failed logins', lambda r: r['failed_logins'], None, 0, ''),
    ('lost connections', lambda r: r['lost'], None, 0, ''),
    ('wrong messages', lambda r: sum(r['wrong'].values()), None, 0, ''),
]
# While everybody connects, a slow server just takes longer: what it does per second says nothing.
NOT_FOR_RUSH = {'cores', 'kbit_per_player', 'packets_per_player'}

# The crowd must not be what is slow.
LONGEST_TURN, MOST_OF_ITS_CPUS = 15, 0.8
# Nor the network, where there is one: from here on packets wait or get lost whatever the server does.
MOST_OF_THE_LINK = 0.8

METRICS = [
    ('Processor, cores', 'cores', 3),
    ('Memory, MB', 'memory_mb', 0),
    ('Memory at most, MB', 'memory_peak_mb', 0),
    ('Download per player, kbit/s', 'kbit_per_player', 0),
    ('Packets to each player, 1/s', 'packets_per_player', 0),
    ('Voice delay, median, ms', 'voice.delay.p50', 1),
    ('Voice delay, 99th percentile, ms', 'voice.delay.p99', 1),
    ('Object delay, 99th percentile, ms', 'objects.delay.p99', 1),
    ('Age of poses nearby, median, ms', 'near_age.p50', 0),
    ('Age of poses nearby, 95th percentile, ms', 'near_age.p95', 0),
    ('Login, median, ms', 'login.p50', 0),
    ('Login, 99th percentile, ms', 'login.p99', 0),
    ('Until everybody is in, s', 'everybody_in', 2),
    ('Start of the server, s', 'start_seconds', 2),
]

# 97.5 % quantiles of Student's t distribution for 1, 2, ... degrees of freedom.
STUDENT = [12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160, 2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086]


def get(result, path):
    for part in path.split('.'):
        if result is None:
            return None
        result = result.get(part)
    return result


def pose_share(result, band):
    poses = result['poses'][band]
    return 100 * poses['rate'] / poses['promised'] if poses and poses['promised'] else None


def problems(result):
    """Why a server was too slow in a measurement; nothing if it was not."""
    if 'error' in result:
        return ['the server failed']
    found = []
    for name, value, least, most, unit in LIMITS:
        value = value(result)
        if value is not None and (least is not None and value < least or most is not None and value > most):
            found.append(f'{name}: {value:,.{0 if value >= 100 else 1}f} {unit}'.strip())
    if result['scenario'] == 'rush' and result['everybody_in'] is None:
        found.append('not everybody was in after a minute')
    return found


def crowd_too_slow(result, cpus):
    # To connect takes the clients a while, so in a rush their turns are long in any case.
    late = result.get('scenario') != 'rush' and (get(result, 'crowd.turn_p99') or 0) > LONGEST_TURN
    return 'error' not in result and (late or result['crowd']['cores'] > MOST_OF_ITS_CPUS * cpus)


def link_too_slow(result, mbit):
    return bool(mbit) and 'error' not in result and result['kbit_per_player'] * result['players'] / 1000 > MOST_OF_THE_LINK * mbit


def ratio(rust, official):
    """Geometric mean of the ratios of each pair, and its 95 % confidence interval."""
    logs = [math.log(a / b) for a, b in zip(rust, official)]
    mean = statistics.mean(logs)
    if len(logs) < 2:
        return math.exp(mean), None, None
    quantile = STUDENT[len(logs) - 2] if len(logs) - 2 < len(STUDENT) else STUDENT[-1]
    margin = quantile * statistics.stdev(logs) / math.sqrt(len(logs))
    return math.exp(mean), math.exp(mean - margin), math.exp(mean + margin)


def check():
    mean, low, high = ratio([2, 2, 2], [1, 1, 1])
    assert all(abs(value - 2) < 1e-9 for value in (mean, low, high))
    # Logarithms 1, 2 and 3: 2 +- 4.303 / sqrt(3)
    mean, low, high = ratio([math.e, math.e ** 2, math.e ** 3], [1, 1, 1])
    assert abs(math.log(mean) - 2) < 1e-9 and abs(math.log(low) + 0.4843) < 1e-3 and abs(math.log(high) - 4.4843) < 1e-3
    lower, upper = halves([[0, 8], [1, 9], [2, 10], [3, 11]])
    assert (lower, upper) == ([0, 1, 8, 9], [2, 3, 10, 11])
    healthy = {'scenario': 'x', 'poses': [None] * 4, 'waiting': 0, 'failed_logins': 0, 'lost': 0, 'wrong': {}, 'voice': {'share': 99.5, 'delay': {'p99': 20}}, 'crowd': {'turn_p99': 2, 'cores': 1}}
    assert not problems(healthy) and not crowd_too_slow(healthy, 4)
    assert problems({**healthy, 'voice': {'share': 98.9, 'delay': {'p99': 101}}}) == ['voice that arrives: 98.9 %', 'voice delay, 99th percentile: 101 ms']
    busy = {**healthy, 'players': 500, 'kbit_per_player': 1700}
    assert link_too_slow(busy, 1000) and not link_too_slow(busy, 2500) and not link_too_slow(busy, None)
    assert problems({**healthy, 'voice': None, 'waiting': 3}) == ['people still not in after 5 s: 3.0']
    assert problems({**healthy, 'scenario': 'rush', 'everybody_in': None}) and crowd_too_slow(healthy, 1)
    Bench({}, []).build()
    parity.run('dotnet', BENCH_DLL, '--check', cwd=BENCH)
    print('the arithmetic is right')


# ---- the machine

def halves(cores):
    """Shares out cores, each given as the processors on it, to the server and the crowd."""
    middle = len(cores) // 2
    return tuple(sorted(cpu for core in part for cpu in core) for part in (cores[:middle], cores[middle:]))


def processors():
    """Half of the cores for each. Two threads of one core must not be shared out."""
    if sys.platform == 'linux':
        cores = {}
        for cpu in sorted(os.sched_getaffinity(0)):
            with open(f'/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list') as file:
                cores.setdefault(file.read().strip(), []).append(cpu)
        return halves(list(cores.values()))
    if os.name == 'nt' and os.cpu_count() <= 64:
        # Windows numbers the threads of a core one after the other.
        return halves([[cpu, cpu + 1] for cpu in range(0, os.cpu_count() - 1, 2)])
    return [], []


def output(*command):
    return subprocess.run(command, capture_output=True, text=True, cwd=SOURCE).stdout.strip()


def machine():
    name = platform.processor()
    if os.name == 'nt':
        name = output('powershell', '-NoProfile', '-Command', '(Get-CimInstance Win32_Processor).Name')
    elif os.path.exists('/proc/cpuinfo'):
        with open('/proc/cpuinfo') as file:
            name = next((line.split(':')[1].strip() for line in file if line.startswith('model name')), name)
    facts = {'processor': name, 'logical processors': os.cpu_count(), 'system': platform.platform()}
    if sys.platform == 'linux':
        for limit in ('rmem_max', 'wmem_max'):
            # Not visible in every container.
            path = f'/proc/sys/net/core/{limit}'
            facts[limit] = int(open(path).read()) if os.path.exists(path) else 'unknown'
    return facts


def versions():
    with open(os.path.join(SOURCE, 'parity', 'upstream.txt')) as file:
        official = file.read().strip()
    changed = output('git', 'status', '--porcelain', '--', 'crates', 'bin', 'Cargo.toml', 'Cargo.lock')
    return {
        'this server': (output('git', 'rev-parse', 'HEAD') or 'unknown') + (' and changes' if changed else ''),
        'official server': official,
        'rustc': output('rustc', '--version'),
        '.NET runtime': max((line.split()[1] for line in output('dotnet', '--list-runtimes').splitlines() if line.startswith('Microsoft.NETCore.App 10.')), default='unknown', key=lambda version: [int(part) for part in version.split('-')[0].split('.')]),
    }


class Remote:
    """Another machine, on which agent.py runs the servers. Everything there is in one folder."""
    FOLDER = 'basis-bench'
    # Takes the source as a tar file and gives back the program in one, so that it does not matter where
    # Docker runs. The system is the oldest the program has to work on.
    DOCKERFILE = '''FROM rust:bookworm
RUN apt-get update && apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu libc6-dev-arm64-cross && rustup target add aarch64-unknown-linux-gnu
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc CARGO_TARGET_DIR=/target
WORKDIR /src
ENTRYPOINT ["sh", "-ec", "tar -x; cargo build -q --release --locked -p basis-server --target $0 >&2; rustc --version > /tmp/rustc.txt; tar -c -C /target/$0/release basis-server-rs -C /tmp rustc.txt"]
'''

    def __init__(self, login, host, port):
        self.login, self.port = login, port
        self.host = host or next(line.split()[1] for line in output('ssh', '-G', login).splitlines() if line.startswith('hostname '))

    def ssh(self, command, **options):
        return subprocess.run(['ssh', '-T', '-o', 'BatchMode=yes', self.login, command], check=True, **options)

    def send(self, files):
        """`files`: (path here, path in the folder there)"""
        command = ['ssh', '-T', '-o', 'BatchMode=yes', self.login, f'mkdir -p {self.FOLDER} && tar -C {self.FOLDER} -x']
        with subprocess.Popen(command, stdin=subprocess.PIPE) as ssh:
            with tarfile.open(fileobj=ssh.stdin, mode='w|') as tar:
                for path, name in files:
                    def readable(entry):
                        entry.mode, entry.uid, entry.gid, entry.uname, entry.gname = 0o755, 0, 0, '', ''
                        return entry
                    tar.add(path, name, filter=readable)
            ssh.stdin.close()
        if ssh.returncode:
            raise SystemExit(f'could not copy to {self.login}')

    def facts(self):
        return json.loads(self.ssh(f'python3 {self.FOLDER}/agent.py facts', stdout=subprocess.PIPE).stdout)

    def check_way(self):
        """Without this, a firewall would look like two servers that let nobody in."""
        command = ['ssh', '-T', '-o', 'BatchMode=yes', self.login, f'python3 {self.FOLDER}/agent.py echo {self.port}']
        with subprocess.Popen(command, stdout=subprocess.PIPE) as ssh, socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
            if ssh.stdout.readline().strip() != b'ready':
                raise SystemExit(f'UDP port {self.port} of {self.login} is in use; choose another with --port=')
            udp.settimeout(0.5)
            for _ in range(6):
                udp.sendto(b'bench', (self.host, self.port))
                try:
                    udp.recvfrom(2048)
                    return
                except OSError:
                    continue
        raise SystemExit(f'UDP packets to port {self.port} of {self.host} do not get through. Does a firewall there or here block them?')

    def prepare(self, runtime):
        """Puts both servers and the .NET runtime of this machine there. Says what that machine is."""
        self.send([(os.path.join(BENCH, 'agent.py'), 'agent.py')])
        self.check_way()
        facts = self.facts()
        target = {'aarch64': 'aarch64-unknown-linux-gnu', 'x86_64': 'x86_64-unknown-linux-gnu'}[facts['machine']]
        docker, built = shutil.which('docker'), os.path.join(BENCH, 'work', 'remote')
        if not docker:
            raise SystemExit('--remote needs Docker to build this server for the other machine')
        parity.run(docker, 'build', '-q', '--platform', 'linux/amd64', '-t', 'basis-bench-build', '-', input=self.DOCKERFILE.encode(), stdout=subprocess.DEVNULL)
        source = io.BytesIO()
        with tarfile.open(fileobj=source, mode='w') as tar:
            for name in ('Cargo.toml', 'Cargo.lock', 'crates', 'bin'):
                tar.add(os.path.join(SOURCE, name), name)
        done = subprocess.run([docker, 'run', '--rm', '-i', '--platform', 'linux/amd64', '-v', 'basis-bench-registry:/usr/local/cargo/registry', '-v', 'basis-bench-target:/target', 'basis-bench-build', target],
                              input=source.getvalue(), stdout=subprocess.PIPE, check=True)
        with tarfile.open(fileobj=io.BytesIO(done.stdout)) as tar:
            tar.extractall(built, filter='data')
        self.send([(os.path.join(built, 'basis-server-rs'), 'rust/basis-server-rs'), (os.path.join(SOURCE, 'parity', 'work', 'csharp'), 'official')])
        if facts['dotnet'] != runtime:
            self.ssh(f'rm -rf {self.FOLDER}/dotnet && curl -sSfL https://dot.net/v1/dotnet-install.sh | bash -s -- --runtime dotnet --version {runtime} --install-dir {self.FOLDER}/dotnet --no-path > /dev/null')
            facts = self.facts()
        with open(os.path.join(built, 'rustc.txt')) as file:
            return facts, file.read().strip()


# ---- measuring

class Bench:
    def __init__(self, options, settings):
        self.remote = Remote(options['remote'], options.get('host'), int(options.get('port', 24296))) if 'remote' in options else None
        self.link = None
        # On a machine of its own the server may use all there is.
        server_cpus, crowd_cpus = ([], []) if self.remote else processors()
        self.server_cpus = [int(cpu) for cpu in options['server-cpus'].split(',')] if 'server-cpus' in options else server_cpus
        self.crowd_cpus = [int(cpu) for cpu in options['crowd-cpus'].split(',')] if 'crowd-cpus' in options else crowd_cpus
        self.settings = settings
        self.disturbed = 0
        self.servers = {
            'rust': os.path.join(SOURCE, 'target', 'release', 'basis-server-rs' + parity.EXE),
            'official': os.path.join(SOURCE, 'parity', 'work', 'csharp', 'BasisNetworkConsole.dll'),
        }

    def build(self):
        parity.prepare()
        parity.run('cargo', 'build', '-q', '--release', '--locked', '-p', 'basis-server', cwd=SOURCE)
        parity.run('dotnet', 'build', 'Bench.csproj', '-c', 'Release', '--nologo', '-v', 'q', cwd=BENCH)
        facts, used = machine(), versions()
        if self.remote:
            there, used['rustc'] = self.remote.prepare(used['.NET runtime'])
            self.link = there['link_mbit']
            self.servers = {'rust': 'rust/basis-server-rs', 'official': 'official/BasisNetworkConsole.dll'}
            facts = {**there['shown'], 'network': f'{self.link or "unknown"} Mbit/s', 'the crowd runs on': f'{facts["processor"]}, {facts["system"]}'}
        return facts, used

    def measure(self, server, scenario, seed, warm_up, seconds):
        command = ['dotnet', BENCH_DLL, '--server=' + self.servers[server], f'--scenario={scenario}', f'--seed={seed}',
                   f'--warm-up={warm_up}', f'--seconds={seconds}', '--directory=' + os.path.join(BENCH, 'work', server)]
        if self.remote:
            command += [f'--login={self.remote.login}', f'--host={self.remote.host}', f'--port={self.remote.port}', f'--agent={Remote.FOLDER}/agent.py']
        if self.server_cpus:
            command += ['--server-cpus=' + ','.join(map(str, self.server_cpus))]
        if self.crowd_cpus:
            command += ['--crowd-cpus=' + ','.join(map(str, self.crowd_cpus))]
            if sys.platform == 'linux':
                command = ['taskset', '-c', ','.join(map(str, self.crowd_cpus))] + command
        command += [f'--set={setting}' for setting in self.settings]
        result = None
        for _ in range(3):
            done = subprocess.run(command, capture_output=True, text=True, encoding='utf-8', errors='replace')
            if done.returncode == 0:
                result = json.loads(done.stdout.splitlines()[-1])
                if not crowd_too_slow(result, len(self.crowd_cpus) or os.cpu_count() // 2):
                    return result
                # Something else may have kept the machine busy. What the server did plays no part in
                # this, so to measure again favours nobody.
                self.disturbed += 1
                print(f'{scenario} {server}: the crowd was too slow, once more', flush=True)
                continue
            print(done.stderr, file=sys.stderr, flush=True)
            # A crowd that fails says nothing about the server, so it may try again.
            if 'the crowd failed' not in done.stderr:
                return {'scenario': scenario, 'error': done.stderr[-2000:]}
        if result is None:
            raise SystemExit('the crowd failed three times')
        return result

    def compare(self, scenario, repetitions, warm_up, seconds, same):
        runs = []
        for seed in range(1, repetitions + 1):
            # Who comes first alternates, in case the machine gets slower or faster with time.
            pair = {}
            for side in ('rust', 'official') if seed % 2 else ('official', 'rust'):
                pair[side] = self.measure('official' if same else side, scenario, seed, warm_up, seconds)
                say(scenario, side, pair[side])
            runs.append(pair)
        return runs

    def capacity(self, server, most, warm_up, seconds):
        """Searches for the largest event this server can host. A size counts if two of three
        measurements go well."""
        tried = {}

        def hosts(players):
            good, bad = 0, 0
            while good < 2 and bad < 2:
                result = self.measure(server, f'crowd-{players}', 1 + good + bad, warm_up, seconds)
                say(f'crowd-{players}', server, result)
                if crowd_too_slow(result, len(self.crowd_cpus) or os.cpu_count() // 2):
                    return 'the crowd was too slow for more'
                if link_too_slow(result, self.link):
                    return 'the network was too slow for more'
                failed = problems(result)
                good, bad = good + (not failed), bad + bool(failed)
                tried.setdefault(players, []).append(result)
            return good == 2

        low, high, players, limit = 0, None, min(50, most), None
        while high is None or high - low > max(10, 0.1 * low):
            fine = hosts(players)
            if isinstance(fine, str):
                # Larger crowds cannot be measured here.
                limit, high = fine, players
            elif fine:
                low = players
            else:
                limit, high = None, players
            if low >= most:
                limit = 'not tried with more'
                break
            players = min(most, 2 * low) if high is None else round((low + high) / 2 / 5) * 5
            if players in (low, high):
                break
        return {'players': low, 'next': high, 'limit': limit, 'runs': tried}


def say(scenario, server, result):
    failed = problems(result)
    cost = '' if 'error' in result else f"{result['cores']:.2f} cores, {result['memory_mb']:.0f} MB"
    print(f"{time.strftime('%H:%M:%S')} {scenario:10} {server:9} {cost}{' - too slow: ' + '; '.join(failed) if failed else ''}", flush=True)


# ---- the report

def number(value, digits):
    return f'{value:,.{digits}f}'


def verdict(runs, side):
    failed = [problems(pair[side]) for pair in runs]
    bad = [found for found in failed if found]
    if not bad:
        return 'yes'
    middle = sorted(bad, key=len)[len(bad) // 2]
    return f"**{'no' if len(bad) == len(runs) else f'not in {len(bad)} of {len(runs)}'}** ({'; '.join(middle[:3])})"


def report(data):
    lines = ['# Benchmark of the Rust and the official Basis server', '']
    if data.get('same'):
        lines += ['**The official server was measured against itself: "Rust" is the official server here too. Every difference below is noise.**', '']
    if data.get('quick'):
        lines += ['**A quick run. It shows that the benchmark works; the figures mean nothing.**', '']
    lines += [f'{data["date"]}, {data["repetitions"]} measurements of each server and scenario, {data["warm_up"]} s to warm up and {data["seconds"]} s measured.', '']
    lines += [f'- {name}: {value}' for name, value in {**data['machine'], **data['versions']}.items()]
    cpus = data['cpus']
    lines += [f"- processors of the server: {cpus['server'] or 'all'}, of the crowd: {cpus['crowd'] or ('half of its machine' if data.get('remote') else 'all')}"]
    lines += [f'- changed setting: {setting}' for setting in data['settings']]

    if data['capacity']:
        lines += ['', '## How many people a server can host', '', 'The largest event, always equally dense, in which nobody would notice that the server is busy.', '', '| Server | People | |', '|---|--:|---|']
        for side, found in data['capacity'].items():
            reason = f"not {found['next']}" if found['next'] and not found['limit'] else found['limit'] or ''
            if found['next'] and not found['limit']:
                result = found['runs'].get(str(found['next'])) or found['runs'].get(found['next'])
                failed = next((problems(run) for run in result if problems(run)), [])
                reason += f" ({'; '.join(failed[:2])})"
            lines.append(f"| {NAMES[side]} | {'at least ' if found['limit'] else ''}{found['players']} | {reason} |")

    lines += ['', '## Does the server keep up?', '', '| Scenario | Rust | Official |', '|---|---|---|']
    for scenario, runs in data['scenarios'].items():
        what = SCENARIOS.get(scenario, 'an event of this size')
        lines.append(f'| {scenario}: {what} | {verdict(runs, "rust")} | {verdict(runs, "official")} |')

    lines += ['', '## Figures', '', 'Medians. The ratio is Rust to official, with its 95 % confidence interval: below 1 the Rust server needs',
              'less or is faster, and "≈" means that the interval contains 1, so that no difference is shown.']
    for scenario, runs in data['scenarios'].items():
        lines += ['', f'### {scenario}', '']
        slow = [NAMES[side] for side in NAMES if any(problems(pair[side]) for pair in runs)]
        if slow:
            lines += [f'{" and ".join(slow)} did not keep up, so **what the servers cost cannot be compared here**.', '']
        lines += ['| | Rust | Official | Ratio |', '|---|--:|--:|---|']
        whole = [pair for pair in runs if not any('error' in result for result in pair.values())]
        for label, path, digits in METRICS:
            if scenario == 'rush' and path in NOT_FOR_RUSH:
                continue
            values = {side: [get(pair[side], path) for pair in whole] for side in NAMES}
            if not whole or any(all(value is None for value in values[side]) for side in NAMES):
                continue
            pairs = [(a, b) for a, b in zip(values['rust'], values['official']) if a and b]
            shown = [number(statistics.median(present), digits) if len(present := [v for v in values[side] if v is not None]) == len(whole) else f'{number(statistics.median(present), digits)} ({len(present)} of {len(whole)})' for side in NAMES]
            text = ''
            if pairs:
                mean, low, high = ratio(*zip(*pairs))
                text = f'{mean:.2f}' if low is None else f"{'≈ ' if low <= 1 <= high else ''}{mean:.2f} ({low:.2f} to {high:.2f})"
            lines.append(f'| {label} | {shown[0]} | {shown[1]} | {text} |')
        for label, value in [('Voice that arrives, %', lambda r: get(r, 'voice.share')), ('Object updates that arrive, %', lambda r: get(r, 'objects.share'))] + [
                (f'Poses up to {most}, % of promised', lambda r, band=band: pose_share(r, band)) for band, most in enumerate(('10 m', '20 m', '40 m', 'any distance'))]:
            values = {side: [found for pair in whole if (found := value(pair[side])) is not None] for side in NAMES}
            if all(values.values()):
                lines.append(f"| {label} | {number(statistics.median(values['rust']), 1)} | {number(statistics.median(values['official']), 1)} | |")

    results = [result for runs in data['scenarios'].values() for pair in runs for result in pair.values() if 'error' not in result]
    slow = sum(crowd_too_slow(result, len(cpus['crowd']) or os.cpu_count() // 2) for result in results)
    others = [result['crowd']['others'] for result in results if result['crowd']['others'] is not None]
    lines += ['', '## Can these figures be trusted?', '']
    lines.append(f'- The crowd was fast enough in {len(results) - slow} of {len(results)} measurements{"; **the others say nothing about the servers**" if slow else ""}.')
    if data.get('disturbed'):
        lines.append(f'- {data["disturbed"]} measurements were thrown away and repeated because the crowd was too slow.')
    if others:
        lines.append(f'- Everything else on the machine{" of the crowd" if data.get("remote") else ""}, the network in the kernel included, took {statistics.median(others):.1f} cores in the middle and {max(others):.1f} at most.')
    remote = [result['remote'] for result in results if result.get('remote')]
    if remote:
        beside = [found['others'] for found in remote]
        lines.append(f'- On the machine of the server, everything but the server, the network in the kernel included, took {statistics.median(beside):.1f} cores in the middle and {max(beside):.1f} at most.')
        for side in NAMES:
            lost = [pair[side]['remote']['dropped'] for runs in data['scenarios'].values() for pair in runs if pair[side].get('remote')]
            lines.append(f'- {NAMES[side]}: its system threw away packets that were not read in time in {sum(count > 0 for count in lost)} of {len(lost)} measurements, {max(lost, default=0):,} at most.')
        # The low bits say what is wrong now, the high ones what has been since the machine started.
        states = {found['throttled'] for found in remote}
        if states == {''}:
            lines.append('- Whether that machine had to slow down is not known.')
        else:
            lines.append('- That machine ' + ('has never had to slow down.' if states == {'throttled=0x0'} else f'**had to slow down** for heat or lack of power at some time since it started: {", ".join(sorted(states))}.'))
    if data.get('link'):
        full = sum(link_too_slow(result, data['link']) for result in results)
        most = max((result['kbit_per_player'] * result['players'] / 1000 for result in results), default=0)
        lines.append(f'- The network carried {most:,.0f} of {data["link"]:,} Mbit/s at most{f"; **in {full} measurements that was too much to judge the servers**" if full else ""}.')
    return '\n'.join(lines) + '\n'


def write(data, name):
    os.makedirs(os.path.join(BENCH, 'results'), exist_ok=True)
    path = os.path.join(BENCH, 'results', name)
    with open(path + '.json', 'w', encoding='utf-8', newline='\n') as file:
        json.dump(data, file, indent=1)
        file.write('\n')
    with open(path + '.md', 'w', encoding='utf-8', newline='\n') as file:
        file.write(report(data))
    return path + '.md'


def main(arguments):
    flags = {argument for argument in arguments if '=' not in argument}
    options = dict(argument[2:].split('=', 1) for argument in arguments if '=' in argument)
    unknown = (flags - {'--quick', '--same', '--check', '--no-capacity'}) | {f'--{name}' for name in options if name not in (
        'only', 'report', 'repetitions', 'seconds', 'warm-up', 'max-players', 'server-cpus', 'crowd-cpus', 'set', 'name', 'remote', 'host', 'port')}
    if unknown:
        raise SystemExit(f'unknown: {" ".join(sorted(unknown))}\n\n{__doc__}')
    if '--check' in flags:
        return check()
    if 'report' in options:
        with open(options['report'], encoding='utf-8') as file:
            data = json.load(file)
        with open(os.path.splitext(options['report'])[0] + '.md', 'w', encoding='utf-8', newline='\n') as file:
            file.write(report(data))
        return None
    quick, same = '--quick' in flags, '--same' in flags
    settings = [argument[6:] for argument in arguments if argument.startswith('--set=')]
    repetitions = int(options.get('repetitions', 1 if quick else 5))
    warm_up, seconds = int(options.get('warm-up', 5 if quick else 20)), int(options.get('seconds', 5 if quick else 30))
    wanted = options['only'].split(',') if 'only' in options else ['friends', 'hangout', 'rush'] if quick else list(SCENARIOS)
    bench = Bench(options, settings)
    facts, used = bench.build()
    data = {'date': time.strftime('%Y-%m-%d'), 'quick': quick, 'same': same, 'repetitions': repetitions, 'warm_up': warm_up, 'seconds': seconds, 'settings': settings,
            'machine': facts, 'versions': used, 'link': bench.link, 'remote': bool(bench.remote), 'cpus': {'server': bench.server_cpus, 'crowd': bench.crowd_cpus}, 'scenarios': {}, 'capacity': {}}
    name = options.get('name', time.strftime('%Y%m%d-%H%M%S'))
    for scenario in wanted:
        data['scenarios'][scenario] = bench.compare(scenario, repetitions, warm_up, seconds, same)
        data['disturbed'] = bench.disturbed
        write(data, name)
    if not (quick or same or '--no-capacity' in flags or 'only' in options):
        for server in NAMES:
            data['capacity'][server] = bench.capacity(server, int(options.get('max-players', 1000)), warm_up, seconds)
            data['disturbed'] = bench.disturbed
            write(data, name)
    print(write(data, name))
    # On a small machine the crowd may well be too slow, but everything has to work.
    errors = sum('error' in result or bool(result['wrong']) for runs in data['scenarios'].values() for pair in runs for result in pair.values())
    if quick and errors:
        raise SystemExit(f'{errors} measurements failed')
    return None


if __name__ == '__main__':
    try:
        main(sys.argv[1:])
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode)
