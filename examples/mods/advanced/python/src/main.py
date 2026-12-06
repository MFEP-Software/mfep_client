import sys
from data import reply

for _ in sys.stdin:
    print(reply(), flush=True)
