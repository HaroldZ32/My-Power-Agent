"""Disposable M72–M78 fault points. Attach only to fixture loopback providers."""
from contextlib import contextmanager
import re
import threading
import time
from uuid import uuid4


class Gate:
    """Park one real worker until another actor explicitly releases it."""

    def __init__(self, timeout=45):
        self.entered, self.release = threading.Event(), threading.Event()
        self.timeout = timeout
        self.start_ns = self.end_ns = None

    def hold(self):
        self.start_ns = time.monotonic_ns()
        self.entered.set()
        try:
            if not self.release.wait(self.timeout):
                raise AssertionError("worker gate timed out")
        finally:
            self.end_ns = time.monotonic_ns()

    def interval(self):
        if self.end_ns is None:
            raise AssertionError("worker has not left the gate")
        return [self.start_ns, self.end_ns]


class HostTrace:
    """Count wire requests separately from post-auth business callbacks.

    Attach after configuring an endpoint. For a Pi Manager, whoami and the
    authenticated reply are separate POSTs. A dropped reply still counts.
    No headers, prompts, credentials, request bodies or results are retained.
    """

    def __init__(self, api, *, drop_reply=None):
        self.api = api
        self.drop_reply = drop_reply
        self._events = []
        self._counts = {}
        self._lock = threading.Lock()
        self._request = threading.local()

    def _record(self, event):
        with self._lock:
            index = self._counts.get(event, 0) + 1
            self._counts[event] = index
            self._events.append((event, index, time.monotonic_ns()))
            return index

    def events(self):
        with self._lock:
            return list(self._events)

    @property
    def posts(self):
        with self._lock:
            return self._counts.get("post", 0)

    @property
    def accepted(self):
        with self._lock:
            return self._counts.get("accepted", 0)

    def __enter__(self):
        trace = self
        api = self.api
        self._handler = api.RequestHandlerClass
        # Model.workflow runs after whoami, Chat.script after bearer validation.
        self._hook = "workflow" if hasattr(api, "workflow") else "script"
        self._callback = getattr(api, self._hook)

        def accepted(*args, **kwargs):
            index = self._record("accepted")
            self._request.drop = self.drop_reply == index
            return self._callback(*args, **kwargs)

        class Traced(self._handler):
            def do_POST(self):
                trace._record("post")
                trace._request.drop = False
                try:
                    super().do_POST()
                except ConnectionError:
                    if not trace._request.drop:
                        raise

            def send_response(self, code, message=None):
                # Close before even the HTTP status line. Let real handler
                # validation failures propagate normally.
                if code == 200 and getattr(trace._request, "drop", False):
                    trace._record("dropped")
                    self.close_connection = True
                    raise ConnectionAbortedError("fixture lost reply")
                super().send_response(code, message)

        self._wrapped = accepted
        setattr(api, self._hook, accepted)
        api.RequestHandlerClass = Traced
        return self

    def __exit__(self, *_):
        self.api.RequestHandlerClass = self._handler
        if getattr(self.api, self._hook) is self._wrapped:
            setattr(self.api, self._hook, self._callback)


@contextmanager
def abort_write(db, table, operation="INSERT"):
    """Fail a real writer (including other connections) in a disposable DB.

    Use a separate fixture connection in autocommit state. SQLite rolls back
    the transaction so an earlier statement cannot leave an orphan receipt.
    """
    if db.in_transaction or operation not in ("INSERT", "UPDATE", "DELETE"):
        raise ValueError("expected idle fixture connection and one write operation")
    if not re.fullmatch(r"[a-z_][a-z0-9_]*", table):
        raise ValueError("invalid table name")
    name = "inject_" + uuid4().hex
    db.execute(f"""CREATE TRIGGER {name} BEFORE {operation} ON "{table}"
                   BEGIN SELECT RAISE(ROLLBACK,'fixture interrupted write'); END""")
    try:
        yield
    finally:
        db.execute(f"DROP TRIGGER {name}")
