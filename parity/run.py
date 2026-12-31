"""Compares this server with the official one.

  python3 parity/run.py [--only=part of a scenario name] [--jobs=8]
      This server against official.txt, which holds what the official server did. Time is simulated.
  python3 parity/run.py --live      Both servers side by side, as released and in real time.
  python3 parity/run.py --record    The same, and writes official.txt if nothing differs.

Needs Rust, the .NET 10 SDK and, for the first build, the "Basis Server" folder of BasisVR/Basis at
the commit in upstream.txt: in parity/upstream or wherever BASIS_SERVER_DIR points.
"""
import glob
import hashlib
import os
import subprocess
import sys

PARITY = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.dirname(PARITY)
EXE = '.exe' if os.name == 'nt' else ''


def run(*command, **options):
    subprocess.run(command, check=True, **options)


def prepare():
    """Builds the official server and the comparison, unless they are there already."""
    digest = hashlib.sha256()
    for path in sorted(glob.glob(os.path.join(PARITY, '*.cs')) + [os.path.join(PARITY, name) for name in ('Parity.csproj', 'upstream.txt')]):
        with open(path, 'rb') as file:
            digest.update(file.read().replace(b'\r\n', b'\n') + b'\0')
    stamp, version = os.path.join(PARITY, 'work', 'built.txt'), digest.hexdigest()
    if os.path.exists(stamp) and open(stamp).read() == version:
        return
    official = os.path.abspath(os.environ.get('BASIS_SERVER_DIR') or os.path.join(PARITY, 'upstream', 'Basis Server'))
    if not os.path.isdir(official):
        raise SystemExit(f'{official} is missing, see the beginning of parity/run.py')
    run('dotnet', 'publish', os.path.join(official, 'BasisServerConsole', 'BasisNetworkConsole.csproj'), '-c', 'Release', '--nologo', '-v', 'q', '-o', 'work/csharp', cwd=PARITY)
    run('dotnet', 'build', 'Parity.csproj', '-c', 'Release', '--nologo', '-v', 'q', f'-p:BasisServerDir={official}', cwd=PARITY)
    with open(stamp, 'w') as file:
        file.write(version)


def compare(*arguments):
    run('dotnet', 'bin/Release/net10.0/Parity.dll', *arguments, cwd=PARITY)


def check_functions(cases, record):
    """What the pure functions make of their inputs. The official code only has to be asked again
    if that has changed since it last agreed, or if the official code has."""
    known, digest = os.path.join(PARITY, 'functions.sha256'), hashlib.sha256()
    for path in (cases, os.path.join(PARITY, 'Oracle.cs'), os.path.join(PARITY, 'upstream.txt')):
        with open(path, 'rb') as file:
            digest.update(file.read().replace(b'\r\n', b'\n') + b'\0')
    if not record and open(known).read().strip() == digest.hexdigest():
        print('same     pure functions: the output the official code agreed with', flush=True)
        return
    compare(f'--oracle={cases}')
    if record:
        with open(known, 'w', newline='\n') as file:
            file.write(digest.hexdigest() + '\n')


def main(arguments):
    prepare()
    live = '--live' in arguments or '--record' in arguments
    profile, features = ('release', ()) if live else ('parity', ('--features', 'virtual-time'))
    run('cargo', 'build', '-q', '--locked', '--profile', profile, '-p', 'basis-server', '-p', 'basis-transport', '--bins', '--example', 'oracle', *features, cwd=SOURCE)
    built = os.path.join(SOURCE, 'target', profile)
    cases = os.path.join(PARITY, 'work', 'oracle.txt')
    with open(cases, 'wb') as file, subprocess.Popen([os.path.join(built, 'examples', 'oracle' + EXE)], stdout=file) as functions:
        try:
            compare('--csharp=work/csharp', '--rust=' + os.path.join(built, 'basis-server-rs' + EXE), *arguments)
        finally:
            failed = functions.wait()
    if failed:
        raise SystemExit('the oracle example failed')
    check_functions(cases, '--record' in arguments)


if __name__ == '__main__':
    try:
        main(sys.argv[1:])
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode)
