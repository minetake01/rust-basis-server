"""Breaks the server on purpose, one way at a time, and checks that the comparison notices.

Run parity/run.sh first, then: python3 parity/mutate.py [part of a name...]
Works on a copy in parity/work/mutants, never on the source itself. Fails if a fault goes unnoticed.
"""
import os
import shutil
import subprocess
import sys

PARITY = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.dirname(PARITY)
WORK = os.path.join(PARITY, 'work', 'mutants')
TREE = os.path.join(WORK, 'src')
PROTOCOL = 'crates/basis-protocol/src/protocol.rs'
TRANSPORT = 'crates/basis-transport/src/transport.rs'
PARTS = 'crates/basis-transport/src/transport/'

# What breaks, where, which text becomes which, and the scenarios that have to notice.
FAULTS = [
    ('voice without its silence byte', PROTOCOL, '    w.put_u8(silence);\n    w.put_bytes(frame);\n    w.into_vec()\n}\n\n/// Voice for `Ann', '    w.put_bytes(frame);\n    w.into_vec()\n}\n\n/// Voice for `Ann', ['voice']),
    ('ids above 255 in one byte', PROTOCOL, 'id > u16::from(u8::MAX)', 'id > 999', ['many arrivals']),
    ('REST takes any key', 'crates/basis-health/src/api.rs', '{AUTHORIZED}', '', ['rest']),
    ('unproven logins take a place', PARTS + 'login.rs', '.filter(|peer| peer.authenticated && peer.did == uuid)', '.filter(|peer| peer.did == uuid)', ['impostors', 'same player twice']),
    ('unproven logins reach handlers', TRANSPORT, 'if !peer.authenticated && channel != AUTH_IDENTITY_CHANNEL {', 'if false && !peer.authenticated {', ['early messages']),
    ('logins never time out', TRANSPORT, 'self.disconnect_peer(addr, "Authentication timeout");', 'let _ = addr;', ['impostors']),
    ('anybody may use admin requests', PARTS + 'admin.rs', 'self.send_back(from, &format!("No permission: {node}"));\n            return Ok(());', 'self.send_back(from, &format!("No permission: {node}"));', ['admin']),
    ('passwords are passed on', PARTS + 'saved.rs', 'let password = std::mem::replace(&mut resource.password, marker);', 'let _ = marker;\n        let password = resource.password.clone();', ['objects']),
    ('a frozen object can be thawed by its creator', PARTS + 'saved.rs', 'own(&current.creator) && !admin && !current.static_admin', 'own(&current.creator) && !admin', ['static objects']),
    ('saved files are not removed', PARTS + 'saved.rs', 'match std::fs::remove_file(file) {\n            Ok(()) => info!("Deleted', 'match Ok::<(), io::Error>(()) {\n            Ok(()) => info!("Deleted', ['restart']),
    ('storage is shared between players', PARTS + 'storing.rs', 'storage.submit(ticket, address, &peer.did, request, limits)', 'storage.submit(ticket, address, "all", request, limits)', ['storage']),
    ('pictures are sent twice', PARTS + 'images.rs', 'if !ready || !image.delivered.insert(player) {', 'image.delivered.insert(player);\n        if !ready {', ['pictures']),
    ('screens start in the middle', PARTS + 'screen_share.rs', 'else if *needs_key && !is_key {', 'else if false && *needs_key && !is_key {', ['screen share']),
    ('players cannot change their address', TRANSPORT, 'known.filter(|_| changed == 1', 'known.filter(|_| false && changed == 1', ['change of address']),
    ('strangers get no answer', TRANSPORT, '| PROP_EMPTY => self.send_raw(&[PROP_PEER_NOT_FOUND], addr),', '| PROP_EMPTY => {}', ['server gone']),
    ('IPv6 is off', TRANSPORT, 'if !c.ipv6_enabled {', 'if true || !c.ipv6_enabled {', ['IPv6']),
    ('introductions name the wrong address', 'crates/basis-p2p/src/introduction.rs', 'build(other.internal, other.external, token, predicted)', 'build(other.external, other.internal, token, predicted)', ['addresses told']),
    ('far players keep attached data', PARTS + 'avatars.rs', 'if far && c.strip_additional_at_low_quality', 'if false && far && c.strip_additional_at_low_quality', ['movement']),
    ('chat is not filtered', PARTS + 'events.rs', 'let text = basis_protocol::wordfilter::filter(&text, &self.blocked_words);', '', ['chat']),
    ('answers are lost when a player moves', TRANSPORT, 'peer.endpoint = addr;', 'peer.endpoint = addr;\n                peer.admitted += 1000;', ['while storing']),
    ('names of groups change in the file', 'crates/basis-permissions/src/store.rs', 'unescape(&rest[..end])', 'rest[..end].to_string()', ['restart']),
    ('operators see the settings of the start', PARTS + 'admin.rs', 'self.shown_peer_limit.store(limit, Ordering::Relaxed);', 'let _ = limit;', ['what is shown']),
    ('repeated log lines are all written', 'crates/basis-logging/src/lib.rs', 'if now < *next {', 'if false && now < *next {', ['repeated log']),
    ('files are overwritten in place', 'crates/basis-config/src/config.rs', 'std::fs::rename(&temporary, path)', 'std::fs::remove_file(&temporary).and_then(|()| std::fs::write(path, content))', ['how files']),
    ('players are not told that the server stops', TRANSPORT, 'self.say_goodbye();', '', ['control']),
    ('a default differs', 'crates/basis-config/default-config.xml', '<WorldsLocked>true<', '<WorldsLocked>false<', ['files of']),
]


def read(path):
    with open(path, encoding='utf8', newline='') as file:
        return file.read()


def write(path, text):
    with open(path, 'w', encoding='utf8', newline='') as file:
        file.write(text)


def damage(text, old, new):
    if old == '{AUTHORIZED}':
        body = text.index('{', text.index('->', text.index('fn is_authorized'))) + 1
        return text[:body] + ' if true { return true; }' + text[body:]
    if old not in text:
        raise SystemExit(f'The source no longer contains: {old}')
    return text.replace(old, new, 1)


def noticed(scenarios, server):
    lines = []
    for scenario in scenarios:
        command = ['dotnet', 'bin/Release/net10.0/Parity.dll', '--csharp=work/csharp', f'--rust={server}', f'--only={scenario}',
                   '--work=' + os.path.join(WORK, 'runs')]
        output = subprocess.run(command, cwd=PARITY, capture_output=True, text=True, encoding='utf8', errors='replace').stdout
        if ' scenarios, ' not in output:
            raise SystemExit(f'The comparison did not run: {output[-500:]}')
        lines += [line for line in output.splitlines() if line.startswith(('DIFFERENT', 'BROKEN'))]
    return lines


def main():
    shutil.rmtree(TREE, ignore_errors=True)
    shutil.copytree(SOURCE, TREE, ignore=shutil.ignore_patterns('target', '.git', 'parity'))
    environment = dict(os.environ, CARGO_TARGET_DIR=os.path.join(WORK, 'target'))
    server = os.path.join(WORK, 'target', 'release', 'basis-server-rs' + ('.exe' if os.name == 'nt' else ''))
    missed = []
    for name, path, old, new, scenarios in FAULTS:
        if sys.argv[1:] and not any(part in name for part in sys.argv[1:]):
            continue
        whole = read(os.path.join(SOURCE, path))
        write(os.path.join(TREE, path), damage(whole, old, new))
        subprocess.run(['cargo', 'build', '--release', '-q', '-p', 'basis-server'], cwd=TREE, env=environment, check=True)
        found = noticed(scenarios, server)
        write(os.path.join(TREE, path), whole)
        print(f'noticed  {name}: {found[0][:110]}' if found else f'MISSED   {name}', flush=True)
        if not found:
            missed.append(name)
    raise SystemExit(f'{len(missed)} faults went unnoticed' if missed else 0)


if __name__ == '__main__':
    main()
