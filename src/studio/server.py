# Crab Studio: a project workspace for Claude Code. Each project is a tab with its own folder and its own Claude Code
# session (resumed every turn, so it keeps context). Serves one page on 127.0.0.1 and streams Claude Code's output
# to it. Standard library only.
#
# Security: loopback only, every API call needs the random token baked into the page (other websites can't read
# the page, and the custom header forces a CORS preflight we never approve), and the Host header must be ours
# (blocks DNS rebinding). The token is also written to token.txt so the taskbar crab can ask us to open a tab.
import json, os, queue, re, secrets, shutil, subprocess, sys, threading, time, uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = 43217
HERE = os.path.dirname(os.path.abspath(__file__))
DATA = HERE
LOGS = os.path.join(DATA, "logs")
STATE = os.path.join(DATA, "projects.json")
TOKEN = secrets.token_urlsafe(24)
MODES = ("acceptEdits", "bypassPermissions", "plan")
lock = threading.RLock()
clients = []          # one queue per open page (SSE)
runs = {}             # slug -> subprocess.Popen while Claude is working


def slugify(name):
    s = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")
    return s or "project"


def load_state():
    try:
        with open(STATE, encoding="utf-8") as f:
            st = json.load(f)
    except (OSError, ValueError):
        st = {}
    st.setdefault("projects", [])
    st.setdefault("tabs", [])
    st.setdefault("active", None)
    return st


def save_state(st):
    tmp = STATE + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(st, f, indent=1)
    os.replace(tmp, STATE)  # atomic: a crash can't leave a half-written project list


def find(st, slug):
    return next((p for p in st["projects"] if p["slug"] == slug), None)


def match(st, said):
    """Project whose name best matches what was said (exact slug, then contains, then shared word)."""
    s = slugify(said)
    ps = st["projects"]
    for test in (lambda p: p["slug"] == s,
                 lambda p: s in p["slug"] or p["slug"] in s,
                 lambda p: any(len(w) > 2 and w in p["slug"].split("-") for w in s.split("-"))):
        hit = next((p for p in ps if test(p)), None)
        if hit:
            return hit
    return None


def create(st, name, folder=None):
    name = name.strip()[:80] or "Untitled"
    name = name[0].upper() + name[1:]
    base = slugify(name)
    slug, n = base, 2
    while find(st, slug):
        slug, n = f"{base}-{n}", n + 1
    folder = os.path.abspath(os.path.expanduser(folder)) if folder else os.path.join(os.path.expanduser("~"), "Projects", name)
    os.makedirs(folder, exist_ok=True)
    p = {"name": name, "slug": slug, "folder": folder, "session": None, "mode": "acceptEdits", "created": time.time(), "used": time.time()}
    st["projects"].append(p)
    return p


def log_path(slug):
    return os.path.join(LOGS, slug + ".jsonl")


def broadcast(msg):
    data = json.dumps(msg)
    with lock:
        for q in list(clients):
            q.put(data)


def emit(slug, item, keep=True):
    """Send an item to every open page; `keep` also appends it to the project's history."""
    item["t"] = time.time()
    if keep:
        os.makedirs(LOGS, exist_ok=True)
        with open(log_path(slug), "a", encoding="utf-8") as f:
            f.write(json.dumps(item) + "\n")
    broadcast({"type": "item", "slug": slug, "item": item})


def clip(s, n=6000):
    s = s if isinstance(s, str) else json.dumps(s)
    return s if len(s) <= n else s[:n] + f"\n... ({len(s) - n} more characters)"


def result_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(c.get("text", "") if isinstance(c, dict) else str(c) for c in content)
    return json.dumps(content)


def run_claude(slug, text):
    with lock:
        st = load_state()
        p = find(st, slug)
        if not p:
            return
        p["used"] = time.time()
        first = not p.get("session")
        if first:
            p["session"] = str(uuid.uuid4())
        save_state(st)
    exe = shutil.which("claude") or os.path.expanduser(r"~\.local\bin\claude.exe")
    args = [exe, "-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages",
            "--permission-mode", p.get("mode", "acceptEdits")]
    args += ["--session-id", p["session"]] if first else ["--resume", p["session"]]
    emit(slug, {"kind": "status", "running": True}, keep=False)
    try:
        proc = subprocess.Popen(args, cwd=p["folder"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                text=True, encoding="utf-8", errors="replace", creationflags=0x08000000)
    except OSError as e:
        emit(slug, {"kind": "error", "text": f"Couldn't start Claude Code: {e}"})
        emit(slug, {"kind": "status", "running": False}, keep=False)
        return
    with lock:
        runs[slug] = proc
    proc.stdin.write(text)
    proc.stdin.close()
    err_lines = []
    threading.Thread(target=lambda: err_lines.extend(proc.stderr), daemon=True).start()
    saw_result = False
    for line in proc.stdout:
        try:
            ev = json.loads(line)
        except ValueError:
            continue
        t = ev.get("type")
        if t == "stream_event":
            e = ev.get("event", {})
            d = e.get("delta", {})
            if e.get("type") == "content_block_delta" and d.get("type") == "text_delta":
                emit(slug, {"kind": "delta", "text": d.get("text", "")}, keep=False)
        elif t == "assistant":
            for b in ev.get("message", {}).get("content", []):
                if b.get("type") == "text" and b.get("text", "").strip():
                    emit(slug, {"kind": "text", "text": b["text"]})
                elif b.get("type") == "tool_use":
                    emit(slug, {"kind": "tool", "id": b.get("id"), "name": b.get("name"), "input": b.get("input", {})})
        elif t == "user":
            content = ev.get("message", {}).get("content", [])
            for b in content if isinstance(content, list) else []:
                if isinstance(b, dict) and b.get("type") == "tool_result":
                    emit(slug, {"kind": "tool_result", "id": b.get("tool_use_id"), "output": clip(result_text(b.get("content"))),
                                "error": bool(b.get("is_error"))})
        elif t == "result":
            saw_result = True
            emit(slug, {"kind": "done", "cost": ev.get("total_cost_usd"), "ms": ev.get("duration_ms"),
                        "error": bool(ev.get("is_error")), "text": ev.get("result", "") if ev.get("is_error") else ""})
    code = proc.wait()
    with lock:
        runs.pop(slug, None)
    if not saw_result:
        msg = "".join(err_lines).strip()[-1500:] or f"Claude Code stopped (exit code {code})."
        if code != 0 and first:  # the session never started: let the next message try a fresh one
            with lock:
                st = load_state()
                q = find(st, slug)
                if q:
                    q["session"] = None
                    save_state(st)
        emit(slug, {"kind": "error", "text": msg})
    emit(slug, {"kind": "status", "running": False}, keep=False)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send(self, code, body, ctype="application/json"):
        b = body if isinstance(body, bytes) else (body if isinstance(body, str) else json.dumps(body)).encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(b)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(b)

    def guard(self, api=True):
        if self.headers.get("Host") not in (f"127.0.0.1:{PORT}", f"localhost:{PORT}"):
            self.send(403, {"error": "bad host"})
            return False
        if api and not secrets.compare_digest(self.headers.get("X-Studio-Token", ""), TOKEN):
            self.send(403, {"error": "bad token"})
            return False
        return True

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        if n > 2_000_000:
            raise ValueError("too big")
        return json.loads(self.rfile.read(n) or b"{}")

    def do_GET(self):
        path = self.path.split("?")[0]
        if path in ("/", "/index.html"):
            if not self.guard(api=False):
                return
            with open(os.path.join(HERE, "index.html"), encoding="utf-8") as f:
                return self.send(200, f.read().replace("__STUDIO_TOKEN__", TOKEN), "text/html; charset=utf-8")
        if path == "/api/events":
            # EventSource can't send headers, so the token rides in the query string here.
            if not self.guard(api=False) or not secrets.compare_digest(self.path.partition("token=")[2], TOKEN):
                return self.send(403, {"error": "bad token"})
            q = queue.Queue()
            with lock:
                clients.append(q)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                self.wfile.write(b": hi\n\n")
                self.wfile.flush()
                while True:
                    try:
                        data = q.get(timeout=15)
                        self.wfile.write(f"data: {data}\n\n".encode())
                    except queue.Empty:
                        self.wfile.write(b": ping\n\n")
                    self.wfile.flush()
            except OSError:
                pass
            finally:
                with lock:
                    if q in clients:
                        clients.remove(q)
            return
        if not self.guard():
            return
        if path == "/api/state":
            with lock:
                st = load_state()
                st["running"] = list(runs)
            return self.send(200, st)
        if path == "/api/history":
            slug = self.path.partition("slug=")[2]
            items = []
            try:
                with open(log_path(slugify(slug)), encoding="utf-8") as f:
                    items = [json.loads(l) for l in f if l.strip()][-600:]
            except OSError:
                pass
            return self.send(200, items)
        self.send(404, {"error": "not found"})

    def do_POST(self):
        if not self.guard():
            return
        try:
            b = self.body()
        except ValueError:
            return self.send(400, {"error": "bad body"})
        path = self.path
        with lock:
            st = load_state()
            if path == "/api/project":
                p = create(st, str(b.get("name", "")), b.get("folder") or None)
                if p["slug"] not in st["tabs"]:
                    st["tabs"].append(p["slug"])
                st["active"] = p["slug"]
                save_state(st)
                broadcast({"type": "state"})
                return self.send(200, p)
            if path == "/api/open":  # from the taskbar crab: open (or make) a project by name
                p = match(st, str(b.get("name", ""))) or create(st, str(b.get("name", "")))
                if p["slug"] not in st["tabs"]:
                    st["tabs"].append(p["slug"])
                st["active"] = p["slug"]
                save_state(st)
                broadcast({"type": "open", "slug": p["slug"]})
                return self.send(200, {"project": p, "clients": len(clients)})
            if path == "/api/tabs":
                st["tabs"] = [s for s in b.get("tabs", []) if find(st, s)]
                st["active"] = b.get("active") if find(st, b.get("active") or "") else (st["tabs"][-1] if st["tabs"] else None)
                save_state(st)
                return self.send(200, {"ok": True})
            if path == "/api/mode":
                p = find(st, b.get("slug", ""))
                if not p or b.get("mode") not in MODES:
                    return self.send(400, {"error": "bad mode"})
                p["mode"] = b["mode"]
                save_state(st)
                return self.send(200, p)
            if path == "/api/send":
                slug, text = b.get("slug", ""), str(b.get("text", "")).strip()
                if not find(st, slug) or not text:
                    return self.send(400, {"error": "nothing to send"})
                if slug in runs:
                    return self.send(409, {"error": "still working"})
                runs[slug] = None  # reserve before the thread starts
        if path == "/api/send":
            emit(slug, {"kind": "user", "text": text})
            threading.Thread(target=run_claude, args=(slug, text), daemon=True).start()
            return self.send(200, {"ok": True})
        if path == "/api/stop":
            with lock:
                proc = runs.get(b.get("slug", ""))
            if proc:
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(proc.pid)], capture_output=True, creationflags=0x08000000)
            return self.send(200, {"ok": True})
        self.send(404, {"error": "not found"})


if __name__ == "__main__":
    os.makedirs(LOGS, exist_ok=True)
    srv = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)  # fails if a Studio is already running: fine
    with open(os.path.join(DATA, "token.txt"), "w", encoding="utf-8") as f:
        f.write(TOKEN)
    srv.serve_forever()
