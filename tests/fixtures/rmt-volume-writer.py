"""Test RMT server with an independently supplied capacity for each medium."""

import os
import sys

mode = sys.argv[1]
commands = sys.stdin.buffer
responses = sys.stdout.buffer
path = commands.readline().removeprefix(b'O').rstrip(b'\n')
assert path in (b'part1', b'part2', b'part3')
flags = int(commands.readline().split()[0])
assert flags & os.O_ACCMODE == os.O_WRONLY


def reply(data):
    responses.write(data)
    responses.flush()


def log(line):
    with open('wire', 'ab') as log_file:
        log_file.write(path + b' ' + line + b'\n')


size = {
    'short': 2048 + 512,
    'second-body': 2048 + 1024,
    'unaligned': 2048 + 511,
}.get(mode, 2048) if path == b'part1' else 131072
position = 0
with open(path, 'wb') as file:
    log(b'open')
    reply(b'A0\n')
    for command in commands:
        if command.startswith(b'W'):
            requested = int(command[1:])
            data = commands.read(requested)
            assert len(data) == requested == 2048
            written = min(size - position, requested)
            if written == 0:
                code = {
                    'eio': b'E5',
                    'enxio': b'E6',
                    'fatal': b'F28',
                    'denied': b'E13',
                }.get(mode, b'E28')
                log(code)
                reply(code + b'\nsimulated medium error\n')
                if mode == 'fatal':
                    break
            else:
                assert file.write(data[:written]) == written
                position += written
                log(b'W%d:%d' % (requested, written))
                reply(b'A%d\n' % written)
        elif command == b'C\n':
            log(b'close')
            file.flush()
            reply(b'E5\nsimulated close failure\n' if mode == 'bad-close' else b'A0\n')
            break
        else:
            raise AssertionError(command)
