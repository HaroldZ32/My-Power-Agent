"""Bounded, descriptor-based access to disposable host session files."""
from contextlib import contextmanager
import os
import stat


MAX_LINE = 8 << 20
MAX_SESSION = 256 << 20
MAX_ROWS = 200_000
MAX_DEPTH = 24
DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


@contextmanager
def _directory(path):
    # Re-open each component relative to its pinned parent. Never follow a
    # directory symlink, including one swapped in during a scan.
    if not path.is_absolute() or ".." in path.parts:
        raise ValueError("invalid session directory")
    fd = os.open("/", DIRECTORY)
    try:
        for name in path.parts[1:]:
            child = os.open(name, DIRECTORY, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


@contextmanager
def session_file(path):
    with _directory(path.parent) as folder:
        fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_NOCTTY,
                     dir_fd=folder)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size > MAX_SESSION:
            raise ValueError("unsafe or oversized session file")
        with os.fdopen(fd, "rb", closefd=False) as stream:
            yield stream
    finally:
        os.close(fd)


def session_paths(root, pattern):
    """Enumerate regular files without following directory aliases."""
    left = MAX_ROWS

    def walk(folder, depth):
        nonlocal left
        if depth > MAX_DEPTH:
            raise ValueError("excessive session directory depth")
        with _directory(folder) as fd, os.scandir(fd) as entries:
            for entry in entries:
                left -= 1
                if left < 0:
                    raise ValueError("excessive session directory size")
                path = folder / entry.name
                if entry.is_dir(follow_symlinks=False):
                    yield from walk(path, depth + 1)
                elif entry.is_file(follow_symlinks=False) and path.match(pattern):
                    yield path

    yield from walk(root, 0)


def read_metadata(stream):
    data = stream.read(MAX_LINE + 1)
    if len(data) > MAX_LINE:
        raise ValueError("oversized session metadata")
    return data


def session_lines(stream):
    # Bound decompressed data as well as the file on disk. Limit readline
    # before JSON parsing, even when an interrupted writer omitted a newline.
    left = MAX_SESSION
    for _ in range(MAX_ROWS):
        line = stream.readline(min(MAX_LINE, left) + 1)
        if not line:
            return
        if len(line) > min(MAX_LINE, left):
            raise ValueError("oversized host record")
        left -= len(line)
        yield line
    if stream.read(1):
        raise ValueError("excessive host records")
