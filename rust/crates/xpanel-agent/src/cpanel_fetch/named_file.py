def named_file(path, readers=()):
    """The bytes of a file that a site's configuration names, read as root; None where a link that is
    not root's leads to it, or where none of `readers`, the users the web server runs as, may read it."""
    import pwd, stat
    try:
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NONBLOCK), 'rb') as f:
            found = os.fstat(f.fileno())
            if not stat.S_ISREG(found.st_mode) or found.st_nlink > 1 or found.st_size > 1 << 20:
                return None
            real = os.readlink('/proc/self/fd/%d' % f.fileno())
            todo, at, links = path.split('/'), '/', 0
            while todo:
                part = todo.pop(0)
                here = os.path.normpath(os.path.join(at, part))
                if stat.S_ISLNK(os.lstat(here).st_mode):
                    links += 1
                    if os.lstat(here).st_uid != 0 or links > 20:
                        return None
                    to = os.readlink(here)
                    todo = to.split('/') + todo
                    at = '/' if to.startswith('/') else at
                else:
                    at = here
            if at != real:
                return None
            if readers and not found.st_mode & stat.S_IROTH:
                users = [u for u in pwd.getpwall() if u.pw_name in readers]
                if not any(found.st_uid == u.pw_uid and found.st_mode & stat.S_IRUSR
                           or found.st_gid == u.pw_gid and found.st_mode & stat.S_IRGRP for u in users):
                    return None
            return f.read()
    except OSError:
        return None
