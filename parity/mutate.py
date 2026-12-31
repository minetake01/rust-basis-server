"""Breaks the server on purpose, one way at a time, and checks that the comparison notices.

  python3 parity/mutate.py [part of a name...]

Works on a copy in parity/work/mutants, never on the source itself. All faults are built into one
server, where `PARITY_FAULT` says which of them is there. Fails if a fault goes unnoticed, or if the
comparison finds something without any.
"""
import os
import subprocess
import sys

from run import prepare

PARITY = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.dirname(PARITY)
WORK = os.path.join(PARITY, 'work', 'mutants')
TREE = os.path.join(WORK, 'src')
PROTOCOL = 'crates/basis-protocol/src/protocol.rs'
SERVER = 'crates/basis-transport/src/server/'
TRANSPORT = 'crates/basis-transport/src/net/transport.rs'

# What breaks, where, which text becomes which, and the scenarios that have to notice. `FAULT` is
# true while this fault is to be there.
FAULTS = [
    ('voice without its silence byte', PROTOCOL, '    w.put_u8(silence);\n    w.put_bytes(frame);\n    w.into_vec()\n}\n\n/// Voice for `Ann', '    if !FAULT {\n        w.put_u8(silence);\n    }\n    w.put_bytes(frame);\n    w.into_vec()\n}\n\n/// Voice for `Ann', ['voice']),
    ('ids above 255 in one byte', PROTOCOL, 'id > u16::from(u8::MAX)', 'id > if FAULT { 999 } else { u16::from(u8::MAX) }', ['many arrivals']),
    ('REST takes any key', 'crates/basis-health/src/api.rs', 'const SCHEME: &str = "Bearer ";', 'const SCHEME: &str = "Bearer ";\n    if FAULT {\n        return true;\n    }', ['rest']),
    ('unproven logins take a place', SERVER + 'login.rs', '.filter(|peer| peer.authenticated && peer.did == uuid)', '.filter(|peer| (FAULT || peer.authenticated) && peer.did == uuid)', ['impostors', 'same player twice']),
    ('unproven logins reach handlers', SERVER + 'mod.rs', 'if !peer.authenticated && channel != AUTH_IDENTITY_CHANNEL {', 'if !FAULT && !peer.authenticated && channel != AUTH_IDENTITY_CHANNEL {', ['early messages']),
    ('logins never time out', SERVER + 'peers.rs', 'self.disconnect_peer(id, "Authentication timeout");', 'if !FAULT {\n                self.disconnect_peer(id, "Authentication timeout");\n            }', ['impostors']),
    ('anybody may use admin requests', SERVER + 'admin.rs', 'self.send_back(from, &format!("No permission: {node}"));\n            return Ok(());', 'self.send_back(from, &format!("No permission: {node}"));\n            if !FAULT {\n                return Ok(());\n            }', ['admin']),
    ('passwords are passed on', SERVER + 'saved.rs', 'let password = std::mem::replace(&mut resource.password, marker);', 'let password = if FAULT { resource.password.clone() } else { std::mem::replace(&mut resource.password, marker) };', ['objects']),
    ('a frozen object can be thawed by its creator', SERVER + 'saved.rs', 'own(&current.creator) && !admin && !current.static_admin', 'own(&current.creator) && !admin && (FAULT || !current.static_admin)', ['static objects']),
    ('saved files are not removed', SERVER + 'saved.rs', 'match std::fs::remove_file(file) {\n            Ok(()) => info!("Deleted', 'match if FAULT { Ok(()) } else { std::fs::remove_file(file) } {\n            Ok(()) => info!("Deleted', ['restart']),
    ('storage is shared between players', SERVER + 'storage/mod.rs', 'storage.submit(ticket, address, &peer.did, request, limits)', 'storage.submit(ticket, address, if FAULT { "all" } else { peer.did.as_str() }, request, limits)', ['storage']),
    ('pictures are sent twice', SERVER + 'images/mod.rs', 'if !ready || !image.delivered.insert(player) {', 'if !ready || !image.delivered.insert(player) && !FAULT {', ['pictures']),
    ('screens start in the middle', SERVER + 'screens/mod.rs', 'else if *needs_key && !is_key {', 'else if !FAULT && *needs_key && !is_key {', ['screen share']),
    ('players cannot change their address', TRANSPORT, 'known.filter(|_| changed == 1', 'known.filter(|_| !FAULT && changed == 1', ['change of address']),
    ('strangers get no answer', TRANSPORT, '            | packet::EMPTY => self.send_raw(&[packet::PEER_NOT_FOUND], addr),', '            | packet::EMPTY => {\n                if !FAULT {\n                    self.send_raw(&[packet::PEER_NOT_FOUND], addr);\n                }\n            }', ['server gone']),
    ('IPv6 is off', TRANSPORT, 'if !c.ipv6_enabled {', 'if FAULT || !c.ipv6_enabled {', ['IPv6']),
    ('introductions name the wrong address', 'crates/basis-p2p/src/introduction.rs', 'build(other.internal, other.external, token, predicted)', 'if FAULT { build(other.external, other.internal, token, predicted) } else { build(other.internal, other.external, token, predicted) }', ['addresses told']),
    ('far players keep attached data', SERVER + 'avatars/mod.rs', 'if far && c.strip_additional_at_low_quality', 'if !FAULT && far && c.strip_additional_at_low_quality', ['movement']),
    ('chat is not filtered', SERVER + 'events.rs', 'let text = basis_protocol::wordfilter::filter(&text, &self.blocked_words);', 'let text = if FAULT { text } else { basis_protocol::wordfilter::filter(&text, &self.blocked_words) };', ['chat']),
    ('answers are lost when a player moves', TRANSPORT, 'connection.address = addr;', 'if !FAULT {\n                connection.address = addr;\n            }', ['while storing']),
    ('names of groups change in the file', 'crates/basis-files/src/xml.rs', 'unescape(value, named_or_numbered)', 'if FAULT { value.to_string() } else { unescape(value, named_or_numbered) }', ['restart']),
    ('operators see the settings of the start', SERVER + 'admin.rs', 'self.status.peer_limit.store(limit, Ordering::Relaxed);', 'if !FAULT {\n            self.status.peer_limit.store(limit, Ordering::Relaxed);\n        }', ['what is shown']),
    ('repeated log lines are all written', 'crates/basis-logging/src/lib.rs', 'if now < *next {', 'if !FAULT && now < *next {', ['repeated log']),
    ('files are overwritten in place', 'crates/basis-files/src/lib.rs', 'std::fs::rename(&temporary, path)', 'if FAULT {\n        return std::fs::remove_file(&temporary).and_then(|()| std::fs::write(path, content));\n    }\n    std::fs::rename(&temporary, path)', ['how files']),
    ('players are not told that the server stops', SERVER + 'mod.rs', 'self.say_goodbye();', 'if !FAULT {\n                    self.say_goodbye();\n                }', ['control']),
    ('a default differs', 'crates/basis-config/src/config.rs', '&TEMPLATE.replace(TEMPLATE_UUID, &new_server_uuid())', '&TEMPLATE.replace(TEMPLATE_UUID, &new_server_uuid()).replace("<WorldsLocked>true<", if FAULT { "<WorldsLocked>false<" } else { "<WorldsLocked>true<" })', ['files of']),
]


def read(path):
    # Not everything is text; this way all of it survives.
    with open(path, encoding='utf8', errors='surrogateescape', newline='') as file:
        return file.read()


def damaged(files):
    """The source with every fault in it."""
    files = dict(files)
    for number, (name, path, old, new, _) in enumerate(FAULTS):
        if old not in files[path]:
            raise SystemExit(f'{name}: the source no longer contains: {old}')
        active = f'std::env::var("PARITY_FAULT").is_ok_and(|fault| fault == "{number}")'
        files[path] = files[path].replace(old, new.replace('FAULT', active), 1)
    return files


def update(tree, files):
    """Leaves alone what is already right, so that cargo only builds what has changed."""
    for folder, _, names in os.walk(tree):
        for name in names:
            path = os.path.join(folder, name)
            if os.path.relpath(path, tree).replace(os.sep, '/') not in files:
                os.remove(path)
    for name, text in files.items():
        path = os.path.join(tree, name)
        if os.path.exists(path) and read(path) == text:
            continue
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, 'w', encoding='utf8', errors='surrogateescape', newline='') as file:
            file.write(text)


def main():
    prepare()
    source = {'Cargo.toml': read(os.path.join(SOURCE, 'Cargo.toml')), 'Cargo.lock': read(os.path.join(SOURCE, 'Cargo.lock'))}
    for top in ('crates', 'bin'):
        for folder, _, names in os.walk(os.path.join(SOURCE, top)):
            for name in names:
                path = os.path.join(folder, name)
                source[os.path.relpath(path, SOURCE).replace(os.sep, '/')] = read(path)
    update(TREE, damaged(source))
    target = os.path.join(SOURCE, 'target')
    subprocess.run(['cargo', 'build', '-q', '--locked', '--profile', 'faults', '-p', 'basis-server', '--features', 'virtual-time', '--target-dir', target], cwd=TREE, check=True)

    chosen = [(number, name, scenarios) for number, (name, _, _, _, scenarios) in enumerate(FAULTS)
              if not sys.argv[1:] or any(part in name for part in sys.argv[1:])]
    faults = os.path.join(WORK, 'faults.txt')
    with open(faults, 'w', encoding='utf8') as file:
        file.writelines(f'{number}|{name}|{",".join(scenarios)}\n' for number, name, scenarios in chosen)
    server = os.path.join(target, 'faults', 'basis-server-rs' + ('.exe' if os.name == 'nt' else ''))
    # Its own ports: parity/run.py may be running as well.
    raise SystemExit(subprocess.run(['dotnet', 'bin/Release/net10.0/Parity.dll', '--csharp=work/csharp', f'--rust={server}', f'--faults={faults}',
                                     '--work=' + os.path.join(WORK, 'runs'), '--ports=26000'], cwd=PARITY).returncode)


if __name__ == '__main__':
    main()
