# Host bootstrap: Python still resolves __main__ and imports against the installed
# entry, while the executable source comes exclusively from its checked snapshot.
import os
import sys

fd, origin, include_origin = sys.argv[1:4]
sys.argv[:4] = [origin]
with os.fdopen(int(fd), 'rb') as stream:
    code = compile(stream.read(), origin, 'exec')
# The bootstrap itself always starts isolated; never import from the caller's
# working directory. Only a service not configured with -I gets its own siblings.
if include_origin == 'origin':
    sys.path.insert(0, os.path.dirname(origin))
main = sys.modules['__main__'].__dict__
main.update(__file__=origin, __package__=None, __cached__=None, __spec__=None)
exec(code, main)
