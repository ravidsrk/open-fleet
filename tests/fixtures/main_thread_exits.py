"""A process whose main thread exits while another thread keeps running (AR-117, #811).

    main_thread_exits.py <marker>

A second thread appends one byte to <marker> every 20 ms. The main thread then leaves through
`pthread_exit` (standard library only: ctypes), which ends that one thread and not the process: on
Linux `/proc/<pid>/stat` then reads state `Z` with `num_threads` 2, the leader's own `cwd` and
`environ` can no longer be read, and the marker keeps growing.
"""
import ctypes
import os
import sys
import threading
import time


def tick(marker):
    fd = os.open(marker, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    while True:
        os.write(fd, b".")
        time.sleep(0.02)


def main():
    threading.Thread(target=tick, args=(sys.argv[1],)).start()
    # CDLL (not PyDLL) releases the interpreter lock for the call, which never returns: the main
    # thread ends here with the lock free, so the other thread runs on.
    ctypes.CDLL(None).pthread_exit(None)


if __name__ == "__main__":
    main()
