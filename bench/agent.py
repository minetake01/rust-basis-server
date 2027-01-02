"""Runs a server on this machine for somebody who measures it from another one. run.py copies this
file there and starts it over SSH. It needs Linux and Python 3, and changes nothing but its folder.

  agent.py facts   Prints what this machine is.
  agent.py echo PORT   Sends UDP packets back for a few seconds, to see whether they get through.
  agent.py serve   Reads what to start as a line of JSON and says when it runs. Every further line is
                   answered with what the server has used so far. At the end of the input, which also
                   comes when the connection breaks, the server is stopped.
"""
import glob
import json
import os
import platform
import random
import shutil
import signal
import socket
import subprocess
import sys
import time

FOLDER = os.path.dirname(os.path.abspath(__file__))
DOTNET = os.path.join(FOLDER, 'dotnet', 'dotnet')
# The machine may have other things to do. Rather than let it run out of memory, the server goes.
LEAST_MEMORY = 512 * 1024 * 1024


def read(path, default=''):
    try:
        with open(path) as file:
            return file.read().strip('\0\n ')
    except OSError:
        return default


def output(*command):
    try:
        return subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, universal_newlines=True).stdout.strip()
    except OSError:
        return ''


def memory(name):
    line = next(line for line in read('/proc/meminfo').splitlines() if line.startswith(name + ':'))
    return int(line.split()[1]) * 1024


def busy():
    """Seconds all processors together have worked."""
    times = [int(part) for part in read('/proc/stat').splitlines()[0].split()[1:]]
    return sum(times[i] for i in (0, 1, 2, 5, 6, 7)) / os.sysconf('SC_CLK_TCK')


def dropped():
    """Packets thrown away because nobody read them in time."""
    names, values = [line.split() for line in read('/proc/net/snmp').splitlines() if line.startswith('Udp:')]
    return int(values[names.index('RcvbufErrors')])


def facts():
    processor = read('/proc/device-tree/model') or next((line.split(':')[1].strip() for line in read('/proc/cpuinfo').splitlines() if line.startswith('model name')), platform.machine())
    # The card the connection came in by, which is the one that gets measured.
    own = os.environ.get('SSH_CONNECTION', '').split()[2:3]
    card = next((line.split()[1] for line in output('ip', '-o', 'addr').splitlines() if own and f' {own[0]}/' in line), '')
    speed = read(f'/sys/class/net/{card}/speed')
    runtimes = glob.glob(os.path.join(FOLDER, 'dotnet', 'shared', 'Microsoft.NETCore.App', '*'))
    print(json.dumps({
        'machine': platform.machine(),
        'cpus': sorted(os.sched_getaffinity(0)),
        'link_mbit': int(speed) if speed.isdigit() else None,
        'dotnet': os.path.basename(runtimes[0]) if runtimes else None,
        'shown': {
            'processor': processor, 'logical processors': os.cpu_count(), 'memory': f'{memory("MemTotal") / 2 ** 30:.0f} GB', 'system': platform.platform(),
            'governor': read('/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor', 'unknown'),
            'rmem_max': read('/proc/sys/net/core/rmem_max', 'unknown'), 'wmem_max': read('/proc/sys/net/core/wmem_max', 'unknown'),
        },
    }))


def echo(port):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
        udp.bind(('', port))
        print('ready', flush=True)
        end = time.monotonic() + 5
        while (left := end - time.monotonic()) > 0:
            udp.settimeout(left)
            try:
                packet, sender = udp.recvfrom(2048)
            except socket.timeout:
                return
            udp.sendto(packet, sender)


def free_port():
    """Below the ports the system hands out by itself."""
    while True:
        port = random.randrange(20000, 30000)
        try:
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp, socket.socket() as tcp:
                udp.bind(('', port))
                tcp.bind(('', port))
                return port
        except OSError:
            continue


class Server:
    def __init__(self, program, port, cpus, settings, transport):
        self.directory = os.path.join(FOLDER, 'run')
        shutil.rmtree(self.directory, ignore_errors=True)
        source = os.path.join(FOLDER, program)
        # Links, to spare the memory card.
        shutil.copytree(os.path.dirname(source), self.directory, copy_function=os.link)
        os.makedirs(os.path.join(self.directory, 'config', 'transports'))
        with open(os.path.join(self.directory, 'config', 'transports', 'litenetlib.xml'), 'w') as file:
            file.write(transport)
        self.port = port
        places = {'{port}': str(self.port), '{health}': str(free_port()), '{directory}': self.directory, '{temp}': '/tmp'}
        environment = dict(os.environ)
        for name, value in settings.items():
            for place, filled in places.items():
                value = value.replace(place, filled)
            environment[name] = value
        command = [os.path.join(self.directory, os.path.basename(program))]
        if program.endswith('.dll'):
            command.insert(0, DOTNET)
        if cpus:
            command = ['taskset', '-c', ','.join(map(str, cpus))] + command
        self.log = os.path.join(self.directory, 'server.log')
        start = time.monotonic()
        with open(self.log, 'wb') as log:
            self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=log, stderr=log, cwd=self.directory, env=environment, start_new_session=True)
        try:
            self.wait(start)
        except BaseException:
            self.stop()
            raise
        self.seconds = time.monotonic() - start

    def wait(self, start):
        while 'Server Worker Threads Booted' not in read(self.log):
            if self.process.poll() is not None or time.monotonic() - start > 120:
                raise RuntimeError(f'the server did not start:\n{read(self.log)[-4000:]}')
            time.sleep(0.005)

    def look(self):
        if self.process.poll() is not None:
            raise RuntimeError(f'the server stopped with exit code {self.process.returncode}:\n{read(self.log)[-4000:]}')
        if memory('MemAvailable') < LEAST_MEMORY:
            raise RuntimeError('the server was stopped because the machine has almost no memory left')
        # What follows the name, which may contain anything.
        fields = read(f'/proc/{self.process.pid}/stat').rsplit(')', 1)[1].split()
        return {
            'processor': (int(fields[11]) + int(fields[12])) / os.sysconf('SC_CLK_TCK'),
            'memory': int(fields[21]) * os.sysconf('SC_PAGE_SIZE'),
            'busy': busy(), 'dropped': dropped(),
        }

    def stop(self):
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.process.wait()


def serve():
    def say(answer):
        print(json.dumps(answer), flush=True)

    # So that the server is stopped as well if this is.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    signal.signal(signal.SIGHUP, lambda *_: sys.exit(1))
    server = None
    try:
        server = Server(**json.loads(sys.stdin.readline()))
        say({'port': server.port, 'seconds': server.seconds})
        for line in sys.stdin:
            # Only a Raspberry Pi can tell whether it had to slow down. Asking takes a while.
            say({**server.look(), 'throttled': output('vcgencmd', 'get_throttled')} if line.strip() == 'last' else server.look())
    except RuntimeError as error:
        say({'error': str(error)})
    finally:
        if server:
            server.stop()


if __name__ == '__main__':
    {'facts': facts, 'serve': serve, 'echo': echo}[sys.argv[1]](*map(int, sys.argv[2:]))
