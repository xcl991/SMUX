#!/usr/bin/env python3
"""SMUX auth gateway.

A dependency-free (Python standard library only) authenticating reverse proxy
that sits in front of the loopback SMUX dashboard.

  internet -> nginx (TLS) -> this gateway (127.0.0.1:9090) -> SMUX (127.0.0.1:8080)

Behaviour:
  * The first account that registers becomes the admin.
  * After that, public registration is closed; only an admin can create users
    from the admin panel.
  * Every dashboard path requires an authenticated session; unauthenticated
    requests are redirected to the login page.

Passwords are stored as PBKDF2-HMAC-SHA256 with a per-user random salt and
compared in constant time. Sessions are random opaque tokens held server-side.
"""

import hashlib
import hmac
import html
import http.client
import json
import os
import secrets
import threading
import time
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

# --------------------------------------------------------------------------- #
# Configuration (overridable via environment)
# --------------------------------------------------------------------------- #
BIND_HOST = os.environ.get("SMUX_GW_BIND_HOST", "127.0.0.1")
BIND_PORT = int(os.environ.get("SMUX_GW_BIND_PORT", "9090"))
UPSTREAM_HOST = os.environ.get("SMUX_UPSTREAM_HOST", "127.0.0.1")
UPSTREAM_PORT = int(os.environ.get("SMUX_UPSTREAM_PORT", "8080"))
STATE_DIR = os.environ.get("SMUX_GW_STATE", "/var/lib/smux-gateway")
USERS_PATH = os.path.join(STATE_DIR, "users.json")

PBKDF2_ITERS = 200_000
SESSION_TTL = 12 * 3600            # absolute session lifetime (seconds)
COOKIE_SESSION = "smux_session"
COOKIE_CSRF = "smux_csrf"

# Per-IP login throttling.
MAX_FAILS = 10                     # failures allowed within FAIL_WINDOW
FAIL_WINDOW = 300                  # sliding window (seconds)
LOCK_TIME = 900                    # lockout duration once tripped (seconds)

MIN_USERNAME = 3
MAX_USERNAME = 32
MIN_PASSWORD = 8
MAX_PASSWORD = 256

PAGE_CSP = (
    "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; "
    "base-uri 'none'; frame-ancestors 'none'"
)
HOP_BY_HOP = {
    "connection", "keep-alive", "proxy-authenticate", "proxy-authorization",
    "te", "trailers", "transfer-encoding", "upgrade", "content-length",
}

_lock = threading.RLock()
_sessions = {}      # token -> {"user": str, "role": str, "expires": float}
_fails = {}         # ip -> [timestamps of recent failures]
_locked = {}        # ip -> unix time until which the ip is locked out


# --------------------------------------------------------------------------- #
# User store
# --------------------------------------------------------------------------- #
def _load_users():
    try:
        with open(USERS_PATH, "r", encoding="utf-8") as handle:
            data = json.load(handle)
    except FileNotFoundError:
        return {"users": {}}
    except (json.JSONDecodeError, OSError):
        return {"users": {}}
    if not isinstance(data, dict) or not isinstance(data.get("users"), dict):
        return {"users": {}}
    return data


def _save_users(data):
    os.makedirs(STATE_DIR, exist_ok=True)
    tmp = USERS_PATH + ".tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(data, handle, indent=2, sort_keys=True)
            handle.flush()
            os.fsync(handle.fileno())
    finally:
        pass
    os.replace(tmp, USERS_PATH)
    try:
        os.chmod(USERS_PATH, 0o600)
    except OSError:
        pass


def hash_password(password):
    salt = secrets.token_bytes(16)
    dk = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, PBKDF2_ITERS)
    return f"pbkdf2_sha256${PBKDF2_ITERS}${salt.hex()}${dk.hex()}"


def verify_password(stored, password):
    try:
        algo, iters, salt_hex, dk_hex = stored.split("$")
        if algo != "pbkdf2_sha256":
            return False
        iters = int(iters)
        salt = bytes.fromhex(salt_hex)
        expected = bytes.fromhex(dk_hex)
    except (ValueError, AttributeError):
        return False
    candidate = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, iters)
    return hmac.compare_digest(candidate, expected)


def valid_username(name):
    if not (MIN_USERNAME <= len(name) <= MAX_USERNAME):
        return False
    return all(c.isalnum() or c in "-_." for c in name)


# --------------------------------------------------------------------------- #
# Sessions
# --------------------------------------------------------------------------- #
def _purge_sessions(now):
    for token in [t for t, s in _sessions.items() if s["expires"] <= now]:
        _sessions.pop(token, None)


def new_session(user, role):
    token = secrets.token_urlsafe(32)
    with _lock:
        _sessions[token] = {"user": user, "role": role, "expires": time.time() + SESSION_TTL}
    return token


def get_session(token):
    if not token:
        return None
    now = time.time()
    with _lock:
        _purge_sessions(now)
        sess = _sessions.get(token)
        if sess and sess["expires"] > now:
            return dict(sess)
    return None


def drop_session(token):
    if token:
        with _lock:
            _sessions.pop(token, None)


# --------------------------------------------------------------------------- #
# Login throttling
# --------------------------------------------------------------------------- #
def throttle_check(ip):
    """Return seconds remaining in a lockout, or 0 if the ip may attempt login."""
    now = time.time()
    with _lock:
        until = _locked.get(ip, 0)
        if until > now:
            return int(until - now)
        if until:
            _locked.pop(ip, None)
            _fails.pop(ip, None)
    return 0


def record_failure(ip):
    now = time.time()
    with _lock:
        window = [t for t in _fails.get(ip, []) if now - t < FAIL_WINDOW]
        window.append(now)
        _fails[ip] = window
        if len(window) >= MAX_FAILS:
            _locked[ip] = now + LOCK_TIME
            _fails.pop(ip, None)


def record_success(ip):
    with _lock:
        _fails.pop(ip, None)
        _locked.pop(ip, None)


# --------------------------------------------------------------------------- #
# HTML
# --------------------------------------------------------------------------- #
STYLE = """
:root { color-scheme: dark;
  --bg:#0a0d13; --panel:#111722; --panel2:#0e141e; --border:#1d2634; --soft:#161e2a;
  --ink:#e7edf6; --muted:#8a97ab; --faint:#5b6678; --accent:#4f8cff;
  --good:#2fb463; --warn:#e3a81a; --bad:#f2555a;
  --mono: ui-monospace, "SF Mono", "JetBrains Mono", Menlo, Consolas, monospace;
  --sans: -apple-system, BlinkMacSystemFont, "Segoe UI", Inter, Roboto, sans-serif; }
* { box-sizing: border-box; }
body { margin: 0; min-height: 100vh; display: grid; place-items: center;
  font: 14px/1.5 var(--sans); padding: 24px; color: var(--ink);
  background: radial-gradient(1000px 500px at 80% -10%, rgba(79,140,255,.08), transparent 60%), var(--bg); }
.card { width: 100%; max-width: 372px; background: linear-gradient(180deg,var(--panel),var(--panel2));
  border: 1px solid var(--border); border-radius: 16px; padding: 30px;
  box-shadow: 0 24px 70px rgba(0,0,0,.5); }
.wide { max-width: 660px; }
.brand { display: flex; align-items: center; gap: 12px; margin-bottom: 22px; }
.logo { width: 34px; height: 34px; border-radius: 10px; flex: none; position: relative;
  background: linear-gradient(145deg, var(--accent), #7db0ff);
  box-shadow: inset 0 0 0 1px rgba(255,255,255,.14), 0 4px 14px rgba(79,140,255,.35); }
.logo::after { content:""; position:absolute; inset:10px; border-radius:3px;
  border:2px solid rgba(10,13,19,.85); border-right-color:transparent; border-bottom-color:transparent; }
h1 { margin: 0; font-size: 17px; letter-spacing: .2em; font-weight: 700; }
.sub { margin: 2px 0 0; color: var(--faint); font-size: 11px; letter-spacing: .12em; text-transform: uppercase; }
label { display: block; margin: 15px 0 6px; font-size: 12px; color: var(--muted); letter-spacing: .03em; }
input { width: 100%; padding: 11px 12px; border-radius: 10px; border: 1px solid var(--border);
  background: var(--panel2); color: var(--ink); font: inherit; }
input:focus { outline: none; border-color: var(--accent); box-shadow: 0 0 0 3px rgba(79,140,255,.18); }
button { width: 100%; margin-top: 22px; padding: 12px; border: 0; border-radius: 10px;
  background: var(--accent); color: #fff; font: inherit; font-weight: 600; cursor: pointer; letter-spacing: .03em; }
button:hover { background: #3f78e6; }
.msg { margin: 0 0 16px; padding: 10px 12px; border-radius: 10px; font-size: 13px; }
.err { background: rgba(242,85,90,.1); border: 1px solid rgba(242,85,90,.35); color: #ffb4b4; }
.ok  { background: rgba(47,180,99,.1); border: 1px solid rgba(47,180,99,.35); color: #9ff0c4; }
.foot { margin-top: 20px; font-size: 12px; color: var(--faint); text-align: center; }
a { color: #6ea8ff; text-decoration: none; }
a:hover { text-decoration: underline; }
table { width: 100%; border-collapse: collapse; margin-top: 8px; font-size: 13px; }
th, td { text-align: left; padding: 9px 10px; border-bottom: 1px solid var(--soft); }
th { color: var(--faint); font-weight: 600; font-size: 11px; letter-spacing: .08em; text-transform: uppercase; }
.pill { font-size: 11px; padding: 2px 9px; border-radius: 999px; border: 1px solid var(--border); color: var(--muted); }
.pill.admin { color: #ffd479; border-color: rgba(227,168,26,.4); }
.row { display: flex; gap: 10px; align-items: flex-end; flex-wrap: wrap; }
.row > div { flex: 1; min-width: 150px; }
.inline-btn { width: auto; margin-top: 0; padding: 7px 12px; font-size: 12px; background: var(--border); }
.inline-btn.danger { background: rgba(242,85,90,.16); }
.inline-btn.danger:hover { background: rgba(242,85,90,.28); }
.topbar { display: flex; justify-content: space-between; align-items: center; margin-bottom: 22px; }
.topbar a { font-size: 13px; color: var(--muted); }
.topbar a:hover { color: var(--ink); }
"""


def page(title, body, wide=False):
    cls = "card wide" if wide else "card"
    return (
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">"
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"
        f"<title>{html.escape(title)}</title><style>{STYLE}</style></head>"
        f"<body><div class=\"{cls}\">{body}</div></body></html>"
    )


def msg_block(kind, text):
    if not text:
        return ""
    return f"<p class=\"msg {kind}\">{html.escape(text)}</p>"


def brand(sub):
    return ("<div class=\"brand\"><span class=\"logo\"></span>"
            f"<div><h1>SMUX</h1><p class=\"sub\">{html.escape(sub)}</p></div></div>")


def login_page(csrf, error=""):
    body = (
        brand("Sign in")
        + msg_block("err", error)
        + "<form method=\"post\" action=\"/gw/login\">"
        f"<input type=\"hidden\" name=\"csrf\" value=\"{html.escape(csrf)}\">"
        "<label for=\"u\">Username</label>"
        "<input id=\"u\" name=\"username\" autocomplete=\"username\" autofocus required>"
        "<label for=\"p\">Password</label>"
        "<input id=\"p\" name=\"password\" type=\"password\" autocomplete=\"current-password\" required>"
        "<button type=\"submit\">Sign in</button></form>"
    )
    return page("SMUX - Sign in", body)


def register_page(csrf, error=""):
    body = (
        brand("Create admin account")
        + msg_block("err", error)
        + "<p class=\"msg ok\">This is the first account. It will be the administrator.</p>"
        "<form method=\"post\" action=\"/gw/register\">"
        f"<input type=\"hidden\" name=\"csrf\" value=\"{html.escape(csrf)}\">"
        "<label for=\"u\">Username</label>"
        "<input id=\"u\" name=\"username\" autocomplete=\"username\" autofocus required>"
        "<label for=\"p\">Password</label>"
        "<input id=\"p\" name=\"password\" type=\"password\" autocomplete=\"new-password\" required>"
        "<label for=\"p2\">Confirm password</label>"
        "<input id=\"p2\" name=\"confirm\" type=\"password\" autocomplete=\"new-password\" required>"
        "<button type=\"submit\">Create admin &amp; sign in</button></form>"
    )
    return page("SMUX - Register", body)


def closed_page():
    body = (
        brand("Registration closed")
        + "<p class=\"msg err\">An administrator already exists. New accounts can only "
        "be created by an admin.</p>"
        "<p class=\"foot\"><a href=\"/gw/login\">Back to sign in</a></p>"
    )
    return page("SMUX - Registration closed", body)


def admin_page(current_user, csrf, users, notice="", error=""):
    rows = ""
    for name in sorted(users):
        info = users[name]
        role = info.get("role", "user")
        pill = "<span class=\"pill admin\">admin</span>" if role == "admin" else "<span class=\"pill\">user</span>"
        you = " (you)" if name == current_user else ""
        if name == current_user:
            action = "<span style=\"color:#6b7a90\">—</span>"
        else:
            action = (
                "<form method=\"post\" action=\"/gw/admin/delete\" style=\"margin:0\">"
                f"<input type=\"hidden\" name=\"csrf\" value=\"{html.escape(csrf)}\">"
                f"<input type=\"hidden\" name=\"username\" value=\"{html.escape(name)}\">"
                "<button class=\"inline-btn danger\" type=\"submit\">Delete</button></form>"
            )
        rows += (
            f"<tr><td>{html.escape(name)}{you}</td><td>{pill}</td><td>{action}</td></tr>"
        )
    body = (
        "<div class=\"topbar\">"
        "<div class=\"brand\"><span class=\"logo\"></span><div><h1>SMUX</h1>"
        "<p class=\"sub\">Admin</p></div></div>"
        "<div><a href=\"/\">Dashboard</a> &nbsp; <a href=\"/gw/logout\">Sign out</a></div></div>"
        + msg_block("ok", notice) + msg_block("err", error)
        + "<table><thead><tr><th>User</th><th>Role</th><th></th></tr></thead>"
        f"<tbody>{rows}</tbody></table>"
        "<h1 style=\"font-size:15px;margin-top:26px\">Add user</h1>"
        "<form method=\"post\" action=\"/gw/admin/create\">"
        f"<input type=\"hidden\" name=\"csrf\" value=\"{html.escape(csrf)}\">"
        "<div class=\"row\">"
        "<div><label for=\"nu\">Username</label><input id=\"nu\" name=\"username\" required></div>"
        "<div><label for=\"np\">Password</label><input id=\"np\" name=\"password\" type=\"password\" required></div>"
        "<div style=\"flex:0\"><label>&nbsp;</label>"
        "<label style=\"margin:0;color:#9aa7bd\"><input type=\"checkbox\" name=\"admin\" value=\"1\" "
        "style=\"width:auto;margin-right:6px\">admin</label></div>"
        "</div><button type=\"submit\">Create user</button></form>"
    )
    return page("SMUX - Admin", body, wide=True)


# --------------------------------------------------------------------------- #
# HTTP handler
# --------------------------------------------------------------------------- #
class Handler(BaseHTTPRequestHandler):
    server_version = "smux-gateway"
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # quieter, systemd-journal friendly
        pass

    # -- helpers ----------------------------------------------------------- #
    def _cookies(self):
        jar = SimpleCookie()
        raw = self.headers.get("Cookie")
        if raw:
            try:
                jar.load(raw)
            except Exception:
                pass
        return jar

    def _client_ip(self):
        xff = self.headers.get("X-Forwarded-For")
        if xff:
            return xff.split(",")[0].strip()
        return self.client_address[0]

    def _is_https(self):
        return self.headers.get("X-Forwarded-Proto", "").lower() == "https"

    def _set_cookie(self, name, value, max_age=None, expire=False):
        parts = [f"{name}={value}", "Path=/", "HttpOnly", "SameSite=Strict"]
        if self._is_https():
            parts.append("Secure")
        if expire:
            parts.append("Max-Age=0")
        elif max_age is not None:
            parts.append(f"Max-Age={max_age}")
        self.send_header("Set-Cookie", "; ".join(parts))

    def _ensure_csrf(self, jar, pending):
        token = jar[COOKIE_CSRF].value if COOKIE_CSRF in jar else ""
        if not token:
            token = secrets.token_urlsafe(24)
            pending.append((COOKIE_CSRF, token))
        return token

    def _send_html(self, status, markup, set_cookies=None, extra=None):
        data = markup.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Content-Security-Policy", PAGE_CSP)
        self.send_header("Referrer-Policy", "same-origin")
        for name, value in (set_cookies or []):
            self._set_cookie(name, value, max_age=SESSION_TTL)
        for name, value in (extra or []):
            self.send_header(name, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    def _redirect(self, location, set_cookies=None, clear_session=False):
        self.send_response(303)
        self.send_header("Location", location)
        self.send_header("Content-Length", "0")
        self.send_header("Cache-Control", "no-store")
        for name, value in (set_cookies or []):
            self._set_cookie(name, value, max_age=SESSION_TTL)
        if clear_session:
            self._set_cookie(COOKIE_SESSION, "", expire=True)
        self.end_headers()

    def _read_form(self):
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            return {}
        if length <= 0 or length > 64 * 1024:
            return {}
        raw = self.rfile.read(length).decode("utf-8", "replace")
        parsed = parse_qs(raw, keep_blank_values=True)
        return {k: v[0] for k, v in parsed.items()}

    def _session(self, jar):
        token = jar[COOKIE_SESSION].value if COOKIE_SESSION in jar else ""
        return token, get_session(token)

    def _csrf_ok(self, jar, form):
        cookie_tok = jar[COOKIE_CSRF].value if COOKIE_CSRF in jar else ""
        form_tok = form.get("csrf", "")
        return bool(cookie_tok) and hmac.compare_digest(cookie_tok, form_tok)

    # -- GET --------------------------------------------------------------- #
    def do_GET(self):
        self._handle(allow_body=False)

    def do_HEAD(self):
        self._handle(allow_body=False)

    def do_POST(self):
        self._handle(allow_body=True)

    def _handle(self, allow_body):
        path = urlparse(self.path).path
        jar = self._cookies()

        # Unauthenticated gateway health check (used by monitors / nginx).
        if path == "/gw/health":
            self._send_html(200, "ok")
            return

        if allow_body:
            self._route_post(path, jar)
        else:
            self._route_get(path, jar)

    # -- GET routes -------------------------------------------------------- #
    def _route_get(self, path, jar):
        pending = []
        _token, sess = self._session(jar)

        if path == "/gw/login":
            if sess:
                self._redirect("/")
                return
            csrf = self._ensure_csrf(jar, pending)
            self._send_html(200, login_page(csrf), set_cookies=pending)
            return

        if path == "/gw/register":
            if sess:
                self._redirect("/")
                return
            with _lock:
                has_users = bool(_load_users()["users"])
            if has_users:
                self._send_html(403, closed_page())
                return
            csrf = self._ensure_csrf(jar, pending)
            self._send_html(200, register_page(csrf), set_cookies=pending)
            return

        if path == "/gw/logout":
            self._redirect("/gw/login", clear_session=True)
            if _token := (jar[COOKIE_SESSION].value if COOKIE_SESSION in jar else ""):
                drop_session(_token)
            return

        if path == "/gw/admin":
            if not sess:
                self._redirect("/gw/login")
                return
            if sess["role"] != "admin":
                self._send_html(403, page("Forbidden", "<h1>403</h1><p class=\"sub\">Admins only</p>"
                                          "<p class=\"foot\"><a href=\"/\">Dashboard</a></p>"))
                return
            csrf = self._ensure_csrf(jar, pending)
            users = _load_users()["users"]
            self._send_html(200, admin_page(sess["user"], csrf, users), set_cookies=pending)
            return

        # Everything else is the protected dashboard -> proxy if authed.
        if not sess:
            self._redirect("/gw/login")
            return
        self._proxy(sess)

    # -- POST routes ------------------------------------------------------- #
    def _route_post(self, path, jar):
        form = self._read_form()

        if path == "/gw/login":
            self._do_login(jar, form)
            return
        if path == "/gw/register":
            self._do_register(jar, form)
            return
        if path == "/gw/admin/create":
            self._do_admin_create(jar, form)
            return
        if path == "/gw/admin/delete":
            self._do_admin_delete(jar, form)
            return

        # SMUX is GET-only; no other POST is meaningful.
        self._send_html(405, page("Not allowed", "<h1>405</h1><p class=\"sub\">Method not allowed</p>"))

    def _do_login(self, jar, form):
        ip = self._client_ip()
        remaining = throttle_check(ip)
        pending = []
        csrf = self._ensure_csrf(jar, pending)
        if remaining:
            self._send_html(429, login_page(csrf, f"Too many attempts. Try again in {remaining}s."),
                            set_cookies=pending)
            return
        if not self._csrf_ok(jar, form):
            self._send_html(400, login_page(csrf, "Session expired, please try again."),
                            set_cookies=pending)
            return
        username = form.get("username", "").strip()
        password = form.get("password", "")
        users = _load_users()["users"]
        info = users.get(username)
        if info and verify_password(info.get("pw", ""), password):
            record_success(ip)
            token = new_session(username, info.get("role", "user"))
            self._redirect("/", set_cookies=[(COOKIE_SESSION, token)])
            return
        record_failure(ip)
        self._send_html(401, login_page(csrf, "Invalid username or password."),
                        set_cookies=pending)

    def _do_register(self, jar, form):
        pending = []
        csrf = self._ensure_csrf(jar, pending)
        with _lock:
            data = _load_users()
            if data["users"]:
                self._send_html(403, closed_page())
                return
        if not self._csrf_ok(jar, form):
            self._send_html(400, register_page(csrf, "Session expired, please try again."),
                            set_cookies=pending)
            return
        username = form.get("username", "").strip()
        password = form.get("password", "")
        confirm = form.get("confirm", "")
        error = self._validate_new(username, password, confirm)
        if error:
            self._send_html(400, register_page(csrf, error), set_cookies=pending)
            return
        with _lock:
            data = _load_users()
            if data["users"]:  # raced another registration
                self._send_html(403, closed_page())
                return
            data["users"][username] = {
                "role": "admin",
                "pw": hash_password(password),
                "created": int(time.time()),
            }
            _save_users(data)
        token = new_session(username, "admin")
        self._redirect("/", set_cookies=[(COOKIE_SESSION, token)])

    def _do_admin_create(self, jar, form):
        _token, sess = self._session(jar)
        if not sess or sess["role"] != "admin":
            self._redirect("/gw/login")
            return
        pending = []
        csrf = self._ensure_csrf(jar, pending)
        users = _load_users()["users"]
        if not self._csrf_ok(jar, form):
            self._send_html(400, admin_page(sess["user"], csrf, users,
                                            error="Session expired, please try again."),
                            set_cookies=pending)
            return
        username = form.get("username", "").strip()
        password = form.get("password", "")
        role = "admin" if form.get("admin") == "1" else "user"
        error = self._validate_new(username, password, password)
        if not error:
            with _lock:
                data = _load_users()
                if username in data["users"]:
                    error = "That username already exists."
                else:
                    data["users"][username] = {
                        "role": role,
                        "pw": hash_password(password),
                        "created": int(time.time()),
                    }
                    _save_users(data)
        users = _load_users()["users"]
        if error:
            self._send_html(400, admin_page(sess["user"], csrf, users, error=error),
                            set_cookies=pending)
        else:
            self._send_html(200, admin_page(sess["user"], csrf, users,
                                            notice=f"Created user '{username}'."),
                            set_cookies=pending)

    def _do_admin_delete(self, jar, form):
        _token, sess = self._session(jar)
        if not sess or sess["role"] != "admin":
            self._redirect("/gw/login")
            return
        pending = []
        csrf = self._ensure_csrf(jar, pending)
        if not self._csrf_ok(jar, form):
            users = _load_users()["users"]
            self._send_html(400, admin_page(sess["user"], csrf, users,
                                            error="Session expired, please try again."),
                            set_cookies=pending)
            return
        target = form.get("username", "").strip()
        notice = error = ""
        if target == sess["user"]:
            error = "You cannot delete your own account."
        else:
            with _lock:
                data = _load_users()
                if target in data["users"]:
                    del data["users"][target]
                    _save_users(data)
                    notice = f"Deleted user '{target}'."
                    # Invalidate any live sessions for the deleted user.
                    for tok in [t for t, s in _sessions.items() if s["user"] == target]:
                        _sessions.pop(tok, None)
                else:
                    error = "No such user."
        users = _load_users()["users"]
        self._send_html(200, admin_page(sess["user"], csrf, users, notice=notice, error=error),
                        set_cookies=pending)

    @staticmethod
    def _validate_new(username, password, confirm):
        if not valid_username(username):
            return (f"Username must be {MIN_USERNAME}-{MAX_USERNAME} characters: "
                    "letters, digits, dot, dash, underscore.")
        if not (MIN_PASSWORD <= len(password) <= MAX_PASSWORD):
            return f"Password must be at least {MIN_PASSWORD} characters."
        if password != confirm:
            return "Passwords do not match."
        return ""

    # -- reverse proxy ----------------------------------------------------- #
    def _proxy(self, sess):
        if self.command not in ("GET", "HEAD"):
            self._send_html(405, page("Not allowed", "<h1>405</h1>"))
            return
        try:
            conn = http.client.HTTPConnection(UPSTREAM_HOST, UPSTREAM_PORT, timeout=8)
            conn.request(self.command, self.path, headers={
                "Host": f"{UPSTREAM_HOST}:{UPSTREAM_PORT}",
                "Accept": self.headers.get("Accept", "*/*"),
                "Connection": "close",
            })
            resp = conn.getresponse()
            body = resp.read()
        except OSError:
            self._send_html(502, page("Unavailable",
                                      "<h1>502</h1><p class=\"sub\">Dashboard is not responding</p>"))
            return
        finally:
            try:
                conn.close()
            except Exception:
                pass

        self.send_response(resp.status)
        for name, value in resp.getheaders():
            if name.lower() in HOP_BY_HOP:
                continue
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)


def main():
    os.makedirs(STATE_DIR, exist_ok=True)
    try:
        os.chmod(STATE_DIR, 0o700)
    except OSError:
        pass
    httpd = ThreadingHTTPServer((BIND_HOST, BIND_PORT), Handler)
    httpd.daemon_threads = True
    print(f"smux-gateway listening on {BIND_HOST}:{BIND_PORT} -> "
          f"{UPSTREAM_HOST}:{UPSTREAM_PORT}", flush=True)
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
