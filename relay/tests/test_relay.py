#!/usr/bin/env python3
"""End-to-end tests for the AlyDeskAi relay (stdlib unittest only).

Simulates a Gemini-style MCP client (discovery -> dynamic registration ->
OAuth 2.1 authorization code + PKCE -> Streamable HTTP MCP) and a fake
paired PC (pair/start -> owner approval -> long-poll -> respond).

Run from relay/:  python3 -m unittest discover -s tests -v
"""
import base64
import hashlib
import http.client
import json
import re
import secrets
import socket
import time
import sys
import tempfile
import threading
import unittest
import urllib.parse
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import relay as relay_mod  # noqa: E402

OWNER_PASSWORD = "test-owner-password"
DEVICE_ID = "test-pc-1"
DEVICE_SECRET = "device-secret-" + "x" * 32
SCREENSHOT_MARKER = "FAKE-SCREENSHOT-DATA-" + "A" * 64
REDIRECT_URI = "https://gemini.example.test/oauth/callback"
SESSION_COOKIE = "__Host-alydeskai_session"  # cookie_secure defaults on


class Client:
    """Minimal HTTP client with manual cookie/redirect handling."""

    def __init__(self, port):
        self.port = port
        self.cookies = {}

    def request(self, method, path, body=None, headers=None, form=False):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=15)
        hdrs = dict(headers or {})
        payload = None
        if body is not None:
            if form:
                payload = urllib.parse.urlencode(body)
                hdrs.setdefault("Content-Type", "application/x-www-form-urlencoded")
            else:
                payload = json.dumps(body)
                hdrs.setdefault("Content-Type", "application/json")
        if self.cookies:
            hdrs.setdefault("Cookie", "; ".join(
                f"{k}={v}" for k, v in self.cookies.items()))
        conn.request(method, path, body=payload, headers=hdrs)
        resp = conn.getresponse()
        raw = resp.read()
        resp_headers = {k.lower(): v for k, v in resp.getheaders()}
        set_cookie = resp_headers.get("set-cookie", "")
        if set_cookie:
            pair = set_cookie.split(";")[0]
            name, _, value = pair.partition("=")
            if value:
                self.cookies[name.strip()] = value.strip()
            else:
                self.cookies.pop(name.strip(), None)
        conn.close()
        try:
            parsed = json.loads(raw) if raw else None
        except ValueError:
            parsed = None
        return resp.status, resp_headers, raw.decode("utf-8", "replace"), parsed


def extract_csrf(page_html):
    match = re.search(r'name="csrf_token" value="([^"]+)"', page_html)
    assert match, "no csrf_token in page"
    return match.group(1)


class FakePC(threading.Thread):
    """Polls the relay and answers commands like the AlyDeskAi PC agent."""

    def __init__(self, port):
        super().__init__(daemon=True)
        self.client = Client(port)
        self.stop_flag = threading.Event()
        self.last_command = None
        self.seen_params = []

    def headers(self):
        return {"X-Device-Id": DEVICE_ID,
                "Authorization": f"Bearer {DEVICE_SECRET}"}

    def run(self):
        while not self.stop_flag.is_set():
            status, _, _, body = self.client.request(
                "GET", "/pc/poll?timeout=2", headers=self.headers())
            if status != 200 or not body:
                continue
            cmd = body["command"]
            self.last_command = cmd
            self.seen_params.append((cmd["method"], cmd["params"]))
            if cmd["method"] == "tools/list":
                result = {"tools": [
                    {"name": "desktop_observe", "description": "observe",
                     "inputSchema": {"type": "object"}},
                    {"name": "desktop_act", "description": "act",
                     "inputSchema": {"type": "object"}}]}
            elif cmd["params"].get("name") == "desktop_observe":
                result = {"content": [{"type": "image", "mimeType": "image/png",
                                       "data": SCREENSHOT_MARKER}],
                          "structuredContent": {"max_size":
                                                cmd["params"]["arguments"]["max_size"]}}
            else:
                result = {"content": [{"type": "text", "text": "done"}]}
            self.client.request("POST", "/pc/respond",
                                {"command_id": cmd["command_id"],
                                 "nonce": cmd["nonce"], "result": result},
                                headers=self.headers())


class RelayTestCase(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        root = Path(cls.tmp.name)
        cls.state_file = root / "state.json"
        cls.audit_file = root / "audit.jsonl"
        config = relay_mod.Config(
            host="127.0.0.1", port=0,
            state_file=str(cls.state_file), audit_file=str(cls.audit_file),
            owner_username="owner",
            owner_password_hash=relay_mod.hash_password(
                OWNER_PASSWORD,
                iterations=relay_mod.PBKDF2_MIN_ITERATIONS),
            command_timeout=10, poll_max_timeout=5,
            rate_limits={k: (10_000, 60) for k in relay_mod.Config().rate_limits},
        )
        cls.server = relay_mod.make_server(config)
        cls.port = cls.server.server_address[1]
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        cls.pc = FakePC(cls.port)
        cls._pair_pc()
        cls.pc.start()

    @classmethod
    def tearDownClass(cls):
        cls.pc.stop_flag.set()
        cls.server.shutdown()
        cls.tmp.cleanup()

    # -- helpers -----------------------------------------------------------
    @classmethod
    def _owner_login(cls, client=None):
        client = client or Client(cls.port)
        status, _, page, _ = client.request("GET", "/login?next=/pair")
        assert status == 200
        status, headers, _, _ = client.request(
            "POST", "/login",
            {"csrf_token": extract_csrf(page), "next": "/pair",
             "username": "owner", "password": OWNER_PASSWORD}, form=True)
        assert status == 302, status
        assert SESSION_COOKIE in client.cookies
        return client, headers

    @classmethod
    def _pair_pc(cls):
        pc = Client(cls.port)
        status, _, _, body = pc.request("POST", "/pc/pair/start", {
            "device_id": DEVICE_ID, "device_secret": DEVICE_SECRET,
            "device_name": "Test PC"})
        assert status == 200 and body["status"] == "pending", body
        cls.pairing_code = body["pairing_code"]
        status, _, _, body = pc.request("POST", "/pc/pair/status", {
            "device_id": DEVICE_ID, "device_secret": DEVICE_SECRET})
        assert body["status"] == "pending"
        owner, _ = cls._owner_login()
        status, _, page, _ = owner.request("GET", "/pair")
        assert status == 200 and "Test PC" in page
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "code": cls.pairing_code,
            "action": "approve"}, form=True)
        assert status == 200 and "Paired" in page, page
        status, _, _, body = pc.request("POST", "/pc/pair/status", {
            "device_id": DEVICE_ID, "device_secret": DEVICE_SECRET})
        assert body["status"] == "approved", body

    def register_client(self, auth_method="none"):
        client = Client(self.port)
        status, _, _, body = client.request("POST", "/register", {
            "client_name": "Gemini (simulated)",
            "redirect_uris": [REDIRECT_URI],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": auth_method})
        self.assertEqual(status, 201, body)
        return body

    def authorize(self, client_id, verifier=None, approve=True):
        """Run login + consent; return (code, verifier, state)."""
        verifier = verifier or secrets.token_urlsafe(48)
        challenge = base64.urlsafe_b64encode(
            hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
        state = secrets.token_urlsafe(12)
        query = urllib.parse.urlencode({
            "response_type": "code", "client_id": client_id,
            "redirect_uri": REDIRECT_URI, "scope": "mcp", "state": state,
            "code_challenge": challenge, "code_challenge_method": "S256"})
        owner, _ = self._owner_login()
        status, _, page, _ = owner.request("GET", f"/authorize?{query}")
        self.assertEqual(status, 200, page)
        self.assertIn("Gemini (simulated)", page)
        form = {"csrf_token": extract_csrf(page), "client_id": client_id,
                "redirect_uri": REDIRECT_URI, "response_type": "code",
                "scope": "mcp", "state": state, "code_challenge": challenge,
                "code_challenge_method": "S256",
                "decision": "approve" if approve else "deny"}
        status, headers, _, _ = owner.request("POST", "/authorize", form, form=True)
        self.assertEqual(status, 302)
        location = urllib.parse.urlparse(headers["location"])
        params = {k: v[0] for k, v in urllib.parse.parse_qs(location.query).items()}
        self.assertEqual(params.get("state"), state)
        return params, verifier

    def get_tokens(self):
        registration = self.register_client()
        params, verifier = self.authorize(registration["client_id"])
        self.assertIn("code", params)
        client = Client(self.port)
        status, _, _, body = client.request("POST", "/token", {
            "grant_type": "authorization_code", "code": params["code"],
            "redirect_uri": REDIRECT_URI, "client_id": registration["client_id"],
            "code_verifier": verifier}, form=True)
        self.assertEqual(status, 200, body)
        self.assertEqual(body["expires_in"], 3600)
        return registration, body

    def mcp(self, token, payload):
        client = Client(self.port)
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        return client.request("POST", "/mcp", payload, headers=headers)

    # -- tests ---------------------------------------------------------------
    def test_discovery_documents(self):
        client = Client(self.port)
        status, headers, _, body = client.request(
            "GET", "/.well-known/oauth-authorization-server")
        self.assertEqual(status, 200)
        self.assertEqual(body["code_challenge_methods_supported"], ["S256"])
        self.assertTrue(body["authorization_endpoint"].endswith("/authorize"))
        self.assertTrue(body["registration_endpoint"].endswith("/register"))
        status, _, _, body = client.request(
            "GET", "/.well-known/oauth-protected-resource")
        self.assertEqual(status, 200)
        self.assertTrue(body["resource"].endswith("/mcp"))
        self.assertEqual(headers["x-content-type-options"], "nosniff")
        self.assertIn("frame-ancestors 'none'", headers["content-security-policy"])

    def test_session_cookie_flags_and_bad_login(self):
        client = Client(self.port)
        status, _, page, _ = client.request("GET", "/login")
        status, headers, page, _ = client.request("POST", "/login", {
            "csrf_token": extract_csrf(page), "next": "/pair",
            "username": "owner", "password": "wrong"}, form=True)
        self.assertIn("Invalid username or password", page)
        self.assertNotIn(SESSION_COOKIE, client.cookies)
        _, headers = self._owner_login()
        cookie = headers["set-cookie"]
        self.assertTrue(cookie.startswith(SESSION_COOKIE + "="), cookie)
        for flag in ("HttpOnly", "Secure", "SameSite=Lax", "Path=/"):
            self.assertIn(flag, cookie)
        self.assertNotIn("Domain=", cookie)  # required for __Host-

    def test_csrf_required_on_owner_forms(self):
        owner, _ = self._owner_login()
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": "bogus", "code": "ABCD-EFGH", "action": "approve"},
            form=True)
        self.assertEqual(status, 400)
        self.assertIn("CSRF", page)

    def test_wrong_pairing_code_rejected(self):
        owner, _ = self._owner_login()
        status, _, page, _ = owner.request("GET", "/pair")
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "code": "ZZZZ-ZZZZ",
            "action": "approve"}, form=True)
        self.assertIn("not recognised", page)

    def test_full_mcp_flow(self):
        _, tokens = self.get_tokens()
        token = tokens["access_token"]

        status, _, _, body = self.mcp(token, {
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {},
                       "clientInfo": {"name": "Gemini", "version": "1"}}})
        self.assertEqual(status, 200, body)
        self.assertEqual(body["result"]["protocolVersion"], "2025-03-26")
        self.assertEqual(body["result"]["serverInfo"]["name"], "alydeskai-relay")

        status, _, raw, _ = self.mcp(token, {
            "jsonrpc": "2.0", "method": "notifications/initialized"})
        self.assertEqual(status, 202)
        self.assertEqual(raw, "")

        status, _, _, body = self.mcp(token, {
            "jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}})
        self.assertEqual(body["result"], {})

        status, _, _, body = self.mcp(token, {
            "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}})
        self.assertEqual(status, 200, body)
        names = [t["name"] for t in body["result"]["tools"]]
        self.assertIn("desktop_observe", names)

        # Oversized observe request must be clamped before reaching the PC.
        status, _, _, body = self.mcp(token, {
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "desktop_observe",
                       "arguments": {"max_size": [3840, 2160]}}})
        self.assertEqual(status, 200, body)
        forwarded = body["result"]["structuredContent"]["max_size"]
        self.assertLessEqual(forwarded[0], 1280)
        self.assertLessEqual(forwarded[1], 800)

        # Missing max_size is forced to the cap, never full resolution.
        status, _, _, body = self.mcp(token, {
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {"name": "desktop_observe", "arguments": {}}})
        self.assertEqual(body["result"]["structuredContent"]["max_size"],
                         [1280, 800])

        status, _, _, body = self.mcp(token, {
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": {"name": "desktop_act", "arguments": {}}})
        self.assertEqual(body["result"]["content"][0]["text"], "done")

        status, _, _, body = self.mcp(token, {
            "jsonrpc": "2.0", "id": 7, "method": "resources/list", "params": {}})
        self.assertEqual(body["error"]["code"], -32601)

    def test_mcp_requires_valid_token(self):
        status, headers, _, _ = self.mcp(None, {
            "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})
        self.assertEqual(status, 401)
        self.assertIn("oauth-protected-resource", headers["www-authenticate"])
        status, _, _, _ = self.mcp("mdr_at_bogus", {
            "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})
        self.assertEqual(status, 401)

    def test_pkce_failure_burns_code_and_code_reuse_rejected(self):
        registration = self.register_client()
        params, verifier = self.authorize(registration["client_id"])
        client = Client(self.port)
        status, _, _, body = client.request("POST", "/token", {
            "grant_type": "authorization_code", "code": params["code"],
            "redirect_uri": REDIRECT_URI, "client_id": registration["client_id"],
            "code_verifier": "w" * 64}, form=True)
        self.assertEqual(status, 400)
        self.assertEqual(body["error"], "invalid_grant")
        # Even the correct verifier cannot redeem the burned code now.
        status, _, _, body = client.request("POST", "/token", {
            "grant_type": "authorization_code", "code": params["code"],
            "redirect_uri": REDIRECT_URI, "client_id": registration["client_id"],
            "code_verifier": verifier}, form=True)
        self.assertEqual(status, 400)

    def test_authorize_rejects_unregistered_redirect_and_no_pkce(self):
        registration = self.register_client()
        owner, _ = self._owner_login()
        query = urllib.parse.urlencode({
            "response_type": "code", "client_id": registration["client_id"],
            "redirect_uri": "https://evil.example.test/cb",
            "code_challenge": "a" * 43, "code_challenge_method": "S256"})
        status, headers, page, _ = owner.request("GET", f"/authorize?{query}")
        self.assertEqual(status, 400)          # no open redirect
        self.assertNotIn("location", headers)
        query = urllib.parse.urlencode({
            "response_type": "code", "client_id": registration["client_id"],
            "redirect_uri": REDIRECT_URI, "state": "s1"})
        status, headers, _, _ = owner.request("GET", f"/authorize?{query}")
        self.assertEqual(status, 302)
        self.assertIn("error=invalid_request", headers["location"])

    def test_consent_deny(self):
        registration = self.register_client()
        params, _ = self.authorize(registration["client_id"], approve=False)
        self.assertEqual(params.get("error"), "access_denied")
        self.assertNotIn("code", params)

    def test_refresh_rotation_and_reuse_revokes_family(self):
        registration, tokens = self.get_tokens()
        client = Client(self.port)
        status, _, _, rotated = client.request("POST", "/token", {
            "grant_type": "refresh_token",
            "refresh_token": tokens["refresh_token"],
            "client_id": registration["client_id"]}, form=True)
        self.assertEqual(status, 200, rotated)
        self.assertNotEqual(rotated["refresh_token"], tokens["refresh_token"])
        # Reusing the old refresh token is treated as theft.
        status, _, _, body = client.request("POST", "/token", {
            "grant_type": "refresh_token",
            "refresh_token": tokens["refresh_token"],
            "client_id": registration["client_id"]}, form=True)
        self.assertEqual(status, 400)
        # The whole family, including the freshly rotated access token, dies.
        status, _, _, _ = self.mcp(rotated["access_token"], {
            "jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}})
        self.assertEqual(status, 401)

    def test_revocation(self):
        registration, tokens = self.get_tokens()
        client = Client(self.port)
        status, _, _, _ = client.request("POST", "/revoke", {
            "token": tokens["access_token"],
            "client_id": registration["client_id"]}, form=True)
        self.assertEqual(status, 200)
        status, _, _, _ = self.mcp(tokens["access_token"], {
            "jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}})
        self.assertEqual(status, 401)
        # Unknown tokens still get 200 (RFC 7009).
        status, _, _, _ = client.request("POST", "/revoke",
                                         {"token": "nope"}, form=True)
        self.assertEqual(status, 200)

    def test_pc_auth_failures_and_replay_rejected(self):
        _, tokens = self.get_tokens()
        status, _, _, _ = self.mcp(tokens["access_token"], {
            "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})
        self.assertEqual(status, 200)
        cmd = self.pc.last_command
        self.assertIsNotNone(cmd)
        pc = Client(self.port)
        # Replay of the already-answered command -> 409.
        status, _, _, body = pc.request("POST", "/pc/respond", {
            "command_id": cmd["command_id"], "nonce": cmd["nonce"],
            "result": {"tools": []}}, headers=self.pc.headers())
        self.assertEqual(status, 409, body)
        # Wrong nonce / wrong secret / unknown command.
        status, _, _, _ = pc.request("POST", "/pc/respond", {
            "command_id": cmd["command_id"], "nonce": "wrong",
            "result": {}}, headers=self.pc.headers())
        self.assertIn(status, (403, 409))
        status, _, _, _ = pc.request(
            "GET", "/pc/poll?timeout=0",
            headers={"X-Device-Id": DEVICE_ID,
                     "Authorization": "Bearer wrong-secret-wrong-secret"})
        self.assertEqual(status, 401)
        status, _, _, _ = pc.request("POST", "/pc/respond", {
            "command_id": "0" * 32, "nonce": "x", "result": {}},
            headers=self.pc.headers())
        self.assertEqual(status, 404)

    def test_no_secrets_at_rest_or_in_audit(self):
        _, tokens = self.get_tokens()
        status, _, _, _ = self.mcp(tokens["access_token"], {
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "desktop_observe", "arguments": {}}})
        self.assertEqual(status, 200)
        state_text = self.state_file.read_text()
        audit_text = self.audit_file.read_text()
        for secret in (OWNER_PASSWORD, DEVICE_SECRET, tokens["access_token"],
                       tokens["refresh_token"], SCREENSHOT_MARKER):
            self.assertNotIn(secret, state_text)
            self.assertNotIn(secret, audit_text)
        self.assertIn("mcp_command_ok", audit_text)

    def test_body_size_cap_and_bad_json(self):
        _, tokens = self.get_tokens()
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=15)
        conn.request("POST", "/mcp", body=b"x" * (300 * 1024), headers={
            "Authorization": f"Bearer {tokens['access_token']}",
            "Content-Type": "application/json"})
        resp = conn.getresponse()
        resp.read()
        conn.close()
        self.assertEqual(resp.status, 413)
        client = Client(self.port)
        status, _, _, _ = client.request("POST", "/register",
                                         {"redirect_uris": ["http://evil.test/cb"]})
        self.assertEqual(status, 400)


    def test_redirect_uri_userinfo_and_control_rejected(self):
        client = Client(self.port)
        for uri in ("https://gemini.example.test@evil.example.test/cb",
                    "https://evil.example.test/cb\r\nSet-Cookie: x",
                    "https://evil.example.test\\@gemini.example.test/cb"):
            status, _, _, _ = client.request(
                "POST", "/register", {"redirect_uris": [uri]})
            self.assertEqual(status, 400, uri)

    def test_client_revocation_kills_tokens(self):
        registration, tokens = self.get_tokens()
        owner, _ = self._owner_login()
        status, _, page, _ = owner.request("GET", "/pair")
        self.assertEqual(status, 200)
        self.assertIn("Registered clients", page)
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "action": "revoke_client",
            "client_id": registration["client_id"]}, form=True)
        self.assertIn("tokens are dead", page)
        status, _, _, _ = self.mcp(tokens["access_token"], {
            "jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}})
        self.assertEqual(status, 401)
        # Refresh is dead too.
        client = Client(self.port)
        status, _, _, _ = client.request("POST", "/token", {
            "grant_type": "refresh_token",
            "refresh_token": tokens["refresh_token"],
            "client_id": registration["client_id"]}, form=True)
        self.assertEqual(status, 401)

    def test_step_up_required_for_pair_approve(self):
        owner, _ = self._owner_login()
        # Backdate this session's password login beyond the step-up window.
        relay = self.server.relay
        digest = relay_mod.sha256_hex(owner.cookies[SESSION_COOKIE])
        with relay.state.lock:
            relay.state.data["sessions"][digest]["auth_time"] = (
                relay_mod.now() - relay_mod.STEP_UP_TTL - 60)
        status, _, page, _ = owner.request("GET", "/pair")
        status, headers, _, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "code": "ABCD-EFGH",
            "action": "approve"}, form=True)
        self.assertEqual(status, 302)
        self.assertIn("/login", headers["location"])

    def test_refresh_family_absolute_expiry(self):
        registration, tokens = self.get_tokens()
        relay = self.server.relay
        digest = relay_mod.sha256_hex(tokens["refresh_token"])
        with relay.state.lock:
            relay.state.data["refresh_tokens"][digest]["family_created"] = (
                relay_mod.now() - relay_mod.REFRESH_FAMILY_TTL - 60)
        client = Client(self.port)
        status, _, _, body = client.request("POST", "/token", {
            "grant_type": "refresh_token",
            "refresh_token": tokens["refresh_token"],
            "client_id": registration["client_id"]}, form=True)
        self.assertEqual(status, 400)
        self.assertIn("family expired", body["error_description"])

    def test_dcr_registry_evicts_never_authorized(self):
        relay = self.server.relay
        with relay.state.lock:
            clients = relay.state.data["clients"]
            filler = 0
            while len(clients) < relay_mod.MAX_CLIENTS:
                clients[f"filler-{filler}"] = {
                    "redirect_uris": ["https://evil.example.test/cb"],
                    "name": "filler", "auth_method": "none",
                    "created": relay_mod.now() - relay_mod.UNUSED_CLIENT_TTL - 60,
                    "authorized": False, "secret_hash": ""}
                filler += 1
        registration = self.register_client()
        self.assertIn("client_id", registration)
        with relay.state.lock:
            self.assertNotIn("filler-0", relay.state.data["clients"])


    # -- regression: pair action allowlist / step-up bypass ------------------
    def _start_pairing(self, device_id, secret):
        pc = Client(self.port)
        status, _, _, body = pc.request("POST", "/pc/pair/start", {
            "device_id": device_id, "device_secret": secret,
            "device_name": "Regression PC"})
        self.assertEqual(status, 200, body)
        self.assertEqual(body["status"], "pending", body)
        return body["pairing_code"]

    def test_pair_unknown_action_cannot_approve_or_bypass_step_up(self):
        secret = "regression-secret-" + "y" * 32
        code = self._start_pairing("regression-pc-1", secret)
        owner, _ = self._owner_login()
        # Stale session: step-up would block a real "approve".
        relay = self.server.relay
        digest = relay_mod.sha256_hex(owner.cookies[SESSION_COOKIE])
        with relay.state.lock:
            relay.state.data["sessions"][digest]["auth_time"] = (
                relay_mod.now() - relay_mod.STEP_UP_TTL - 60)
        status, _, page, _ = owner.request("GET", "/pair")
        csrf = extract_csrf(page)
        for action in ("", "Approve", "approve ", "yes", "revoke", "x"):
            status, _, page, _ = owner.request("POST", "/pair", {
                "csrf_token": csrf, "code": code, "action": action},
                form=True)
            self.assertEqual(status, 400, (action, page))
            self.assertIn("Unknown action", page)
        with relay.state.lock:
            self.assertNotIn("regression-pc-1", relay.state.data["devices"])
        # Even a fresh session cannot approve via an unknown action...
        owner, _ = self._owner_login()
        status, _, page, _ = owner.request("GET", "/pair")
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "code": code,
            "action": "whatever"}, form=True)
        self.assertEqual(status, 400, page)
        with relay.state.lock:
            self.assertNotIn("regression-pc-1", relay.state.data["devices"])
        # ...but the real approve still works, then clean up.
        status, _, page, _ = owner.request("GET", "/pair")
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "code": code,
            "action": "approve"}, form=True)
        self.assertIn("Paired", page)
        status, _, page, _ = owner.request("GET", "/pair")
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "action": "revoke_device",
            "device_id": "regression-pc-1"}, form=True)
        self.assertIn("Device revoked", page)

    def test_session_rotation_on_login(self):
        owner, _ = self._owner_login()
        old_token = owner.cookies[SESSION_COOKIE]
        # Logging in again (step-up) rotates: old session dies.
        status, _, page, _ = owner.request("GET", "/login?next=/pair")
        status, headers, _, _ = owner.request("POST", "/login", {
            "csrf_token": extract_csrf(page), "next": "/pair",
            "username": "owner", "password": OWNER_PASSWORD}, form=True)
        self.assertEqual(status, 302)
        self.assertNotEqual(owner.cookies[SESSION_COOKIE], old_token)
        stale = Client(self.port)
        stale.cookies[SESSION_COOKIE] = old_token
        status, headers, _, _ = stale.request("GET", "/pair")
        self.assertEqual(status, 302)
        self.assertIn("/login", headers["location"])
        status, _, page, _ = owner.request("GET", "/pair")
        self.assertEqual(status, 200)

    def test_session_limit_evicts_oldest(self):
        relay = self.server.relay
        seeded = {}
        base = relay_mod.now() - 10_000
        for i in range(relay_mod.MAX_SESSIONS + 5):
            digest = relay_mod.sha256_hex(f"seeded-session-{i}")
            seeded[digest] = {"exp": relay_mod.now() + 3600,
                              "csrf": "x", "auth_time": base + i,
                              "created": base + i}
        with relay.state.lock:
            relay.state.data["sessions"].update(seeded)
        try:
            owner, _ = self._owner_login()
            with relay.state.lock:
                sessions = relay.state.data["sessions"]
                self.assertLessEqual(len(sessions), relay_mod.MAX_SESSIONS)
                # The oldest seeded sessions were evicted first.
                self.assertNotIn(relay_mod.sha256_hex("seeded-session-0"),
                                 sessions)
                self.assertIn(
                    relay_mod.sha256_hex(owner.cookies[SESSION_COOKIE]),
                    sessions)
        finally:
            with relay.state.lock:
                for digest in seeded:
                    relay.state.data["sessions"].pop(digest, None)

    def test_host_header_not_reflected_into_discovery(self):
        client = Client(self.port)
        status, _, _, body = client.request(
            "GET", "/.well-known/oauth-authorization-server",
            headers={"Host": "evil.example.test",
                     "X-Forwarded-Proto": "https",
                     "X-Forwarded-Host": "evil.example.test"})
        self.assertEqual(status, 200)
        self.assertNotIn("evil.example.test", body["issuer"])
        self.assertTrue(body["issuer"].startswith("http://127.0.0.1"),
                        body["issuer"])

    def test_unauthenticated_pc_requests_do_not_consume_device_bucket(self):
        relay = self.server.relay
        with relay.limiter.lock:
            relay.limiter.events.pop("pc_device:victim-pc-9", None)
        pc = Client(self.port)
        for _ in range(5):
            status, _, _, _ = pc.request(
                "GET", "/pc/poll?timeout=0",
                headers={"X-Device-Id": "victim-pc-9",
                         "Authorization": "Bearer wrong-secret-wrong"})
            self.assertEqual(status, 401)
            status, _, _, _ = pc.request(
                "POST", "/pc/respond",
                {"command_id": "0" * 32, "nonce": "x", "result": {}},
                headers={"X-Device-Id": "victim-pc-9",
                         "Authorization": "Bearer wrong-secret-wrong"})
            self.assertEqual(status, 401)
        with relay.limiter.lock:
            self.assertNotIn("pc_device:victim-pc-9",
                             relay.limiter.events)

    def test_revoked_device_poll_never_receives_command(self):
        secret = "revoke-poll-secret-" + "z" * 32
        device_id = "revoke-poll-pc"
        code = self._start_pairing(device_id, secret)
        owner, _ = self._owner_login()
        status, _, page, _ = owner.request("GET", "/pair")
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "code": code,
            "action": "approve"}, form=True)
        self.assertIn("Paired", page)
        relay = self.server.relay

        def enqueue(cid):
            cmd = relay_mod.Command(
                command_id=cid, device_id=device_id, nonce="n-" + cid,
                method="tools/call",
                params={"name": "desktop_act", "arguments": {}},
                tool_name="desktop_act", created=relay_mod.now(),
                expires=relay_mod.now() + 60)
            self.assertTrue(relay.queue.enqueue(cmd))
            return cmd

        queued_before_revoke = enqueue("revoke-cmd-before")
        poll_result = {}

        def poll():
            pc = Client(self.port)
            poll_result["r"] = pc.request(
                "GET", "/pc/poll?timeout=5",
                headers={"X-Device-Id": device_id,
                         "Authorization": f"Bearer {secret}"})

        # Revoke fails the already-queued command immediately.
        status, _, page, _ = owner.request("GET", "/pair")
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "action": "revoke_device",
            "device_id": device_id}, form=True)
        self.assertIn("Device revoked", page)
        self.assertTrue(queued_before_revoke.answered)
        self.assertIsNotNone(queued_before_revoke.error)
        relay.queue.finish(queued_before_revoke)
        # Second half: a poll that authenticated while paired and is
        # waiting when the owner revokes must get 401 at delivery
        # time, never a command enqueued after the revoke.
        code = self._start_pairing(device_id, secret)
        owner, _ = self._owner_login()
        status, _, page, _ = owner.request("GET", "/pair")
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "code": code,
            "action": "approve"}, form=True)
        self.assertIn("Paired", page)
        thread = threading.Thread(target=poll, daemon=True)
        thread.start()
        time.sleep(0.5)  # poll is authenticated and waiting
        status, _, page, _ = owner.request("GET", "/pair")
        status, _, page, _ = owner.request("POST", "/pair", {
            "csrf_token": extract_csrf(page), "action": "revoke_device",
            "device_id": device_id}, form=True)
        self.assertIn("Device revoked", page)
        late = enqueue("revoke-cmd-late")
        thread.join(timeout=10)
        self.assertFalse(thread.is_alive())
        status, _, raw, body = poll_result["r"]
        self.assertEqual(status, 401, raw)
        self.assertNotIn("revoke-cmd-late", raw)
        self.assertTrue(late.answered)
        self.assertIsNotNone(late.error)
        relay.queue.finish(late)

    def test_revoke_requires_authenticated_owning_client(self):
        registration, tokens = self.get_tokens()
        client = Client(self.port)
        # No client auth at all: 200 (RFC 7009) but token survives.
        status, _, _, _ = client.request(
            "POST", "/revoke", {"token": tokens["access_token"]}, form=True)
        self.assertEqual(status, 200)
        status, _, _, _ = self.mcp(tokens["access_token"], {
            "jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}})
        self.assertEqual(status, 200)
        # A different (authenticated) client cannot revoke it either.
        other = self.register_client()
        status, _, _, _ = client.request("POST", "/revoke", {
            "token": tokens["access_token"],
            "client_id": other["client_id"]}, form=True)
        self.assertEqual(status, 200)
        status, _, _, _ = self.mcp(tokens["access_token"], {
            "jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}})
        self.assertEqual(status, 200)
        # The owning client can.
        status, _, _, _ = client.request("POST", "/revoke", {
            "token": tokens["access_token"],
            "client_id": registration["client_id"]}, form=True)
        self.assertEqual(status, 200)
        status, _, _, _ = self.mcp(tokens["access_token"], {
            "jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}})
        self.assertEqual(status, 401)

    def test_revoke_confidential_client_wrong_secret(self):
        registration = self.register_client("client_secret_post")
        params, verifier = self.authorize(registration["client_id"])
        client = Client(self.port)
        status, _, _, tokens = client.request("POST", "/token", {
            "grant_type": "authorization_code", "code": params["code"],
            "redirect_uri": REDIRECT_URI,
            "client_id": registration["client_id"],
            "client_secret": registration["client_secret"],
            "code_verifier": verifier}, form=True)
        self.assertEqual(status, 200, tokens)
        status, _, _, _ = client.request("POST", "/revoke", {
            "token": tokens["refresh_token"],
            "client_id": registration["client_id"],
            "client_secret": "wrong-secret"}, form=True)
        self.assertEqual(status, 200)
        # Refresh family survived the unauthenticated revoke attempt.
        status, _, _, rotated = client.request("POST", "/token", {
            "grant_type": "refresh_token",
            "refresh_token": tokens["refresh_token"],
            "client_id": registration["client_id"],
            "client_secret": registration["client_secret"]}, form=True)
        self.assertEqual(status, 200, rotated)


class UnitTestCase(unittest.TestCase):
    def test_password_hash_roundtrip(self):
        stored = relay_mod.hash_password("hunter2")
        self.assertTrue(stored.startswith(
            f"pbkdf2_sha256${relay_mod.PBKDF2_MIN_ITERATIONS}$"))
        self.assertTrue(relay_mod.verify_password_hash("hunter2", stored))
        self.assertFalse(relay_mod.verify_password_hash("hunter3", stored))
        self.assertFalse(relay_mod.verify_password_hash("hunter2", "garbage"))
        with self.assertRaises(ValueError):
            relay_mod.hash_password("hunter2", iterations=1_000)

    @staticmethod
    def _fake_hash(iterations=relay_mod.PBKDF2_MIN_ITERATIONS,
                   salt=b"s" * 16, dk=b"d" * 32):
        return "pbkdf2_sha256${}${}${}".format(
            iterations,
            base64.b64encode(salt).decode(),
            base64.b64encode(dk).decode())

    def test_pbkdf2_weak_or_malformed_hashes_rejected(self):
        weak = [
            self._fake_hash(iterations=1_000),          # too few iterations
            self._fake_hash(iterations=599_999),
            self._fake_hash(salt=b"s" * 8),             # short salt
            self._fake_hash(salt=b""),                  # empty salt
            self._fake_hash(dk=b"d" * 16),              # truncated key
            self._fake_hash(dk=b"d"),                   # 1-byte key
            self._fake_hash(dk=b"d" * 128),             # oversized key
            self._fake_hash() + "$extra",               # extra field
            self._fake_hash().replace("$600000$", "$+600000$"),
            self._fake_hash().replace("$600000$", "$ 600000$"),
            "pbkdf2_sha256$600000$not!b64$" + base64.b64encode(b"d" * 32).decode(),
            # non-canonical base64 (padding stripped)
            self._fake_hash().rstrip("="),
        ]
        for stored in weak:
            self.assertIsNone(relay_mod.parse_password_hash(stored), stored)
            self.assertFalse(
                relay_mod.verify_password_hash("hunter2", stored), stored)
            cfg = relay_mod.Config(owner_password_hash=stored)
            with self.assertRaises(SystemExit, msg=stored):
                cfg.check_owner_config()
        cfg = relay_mod.Config(owner_password_hash=self._fake_hash())
        cfg.check_owner_config()  # structurally strong hash is accepted

    def test_clamp_observe(self):
        params = relay_mod.clamp_observe_params(
            {"name": "desktop_observe", "arguments": {"max_size": [800, 600]}})
        self.assertEqual(params["arguments"]["max_size"], [800, 600])
        params = relay_mod.clamp_observe_params(
            {"name": "desktop_observe", "arguments": {"max_size": [1280, 1600]}})
        self.assertEqual(params["arguments"]["max_size"], [640, 800])
        params = relay_mod.clamp_observe_params(
            {"name": "desktop_observe", "arguments": {"max_size": "huge"}})
        self.assertEqual(params["arguments"]["max_size"], [1280, 800])

    def test_command_redelivered_after_grace_until_answered(self):
        queue = relay_mod.CommandQueue()
        cmd = relay_mod.Command(
            command_id="c1", device_id="pc", nonce="n1",
            method="tools/list", params={}, tool_name="",
            created=relay_mod.now(), expires=relay_mod.now() + 60)
        queue.enqueue(cmd)
        self.assertIs(queue.poll("pc", 0), cmd)
        # Immediately re-polling does not redeliver.
        self.assertIsNone(queue.poll("pc", 0))
        # After the grace (zombie poller / restarted PC), it redelivers.
        cmd.delivered_at -= relay_mod.REDELIVER_AFTER_SECS + 1
        self.assertIs(queue.poll("pc", 0), cmd)
        # Answering is still exactly-once.
        self.assertEqual(queue.respond("pc", "c1", "n1", {"tools": []}, None)[0], 200)
        self.assertEqual(queue.respond("pc", "c1", "n1", {"tools": []}, None)[0], 409)
        self.assertIsNone(queue.poll("pc", 0))

    def test_command_queue_cap(self):
        queue = relay_mod.CommandQueue()
        for i in range(relay_mod.MAX_PENDING_COMMANDS):
            cmd = relay_mod.Command(
                command_id=f"c{i}", device_id="pc", nonce=f"n{i}",
                method="tools/list", params={}, tool_name="",
                created=relay_mod.now(), expires=relay_mod.now() + 60)
            self.assertTrue(queue.enqueue(cmd))
        overflow = relay_mod.Command(
            command_id="overflow", device_id="pc", nonce="nx",
            method="tools/list", params={}, tool_name="",
            created=relay_mod.now(), expires=relay_mod.now() + 60)
        self.assertFalse(queue.enqueue(overflow))

    def test_rate_limiter_key_cap(self):
        limiter = relay_mod.RateLimiter({"bucket": (100, 3600)})
        limiter.MAX_KEYS = 5
        for i in range(5):
            self.assertTrue(limiter.allow("bucket", f"k{i}")[0])
        # A sixth distinct (attacker-rotated) key fails closed.
        self.assertFalse(limiter.allow("bucket", "k-new")[0])
        # Existing keys still work.
        self.assertTrue(limiter.allow("bucket", "k0")[0])

    def test_public_url_must_be_https_off_loopback(self):
        cfg = relay_mod.Config(
            owner_password_plain="a-long-enough-password",
            public_url="http://relay.example.com")
        with self.assertRaises(SystemExit):
            cfg.check_owner_config()
        cfg.public_url = "http://127.0.0.1:8080"
        cfg.check_owner_config()  # loopback dev is fine
        cfg.public_url = "https://relay.example.com"
        with self.assertRaises(SystemExit):  # plain password + public URL
            cfg.check_owner_config()

    def test_default_bind_is_loopback(self):
        self.assertEqual(relay_mod.Config().host, "127.0.0.1")

    def test_plain_password_refused_on_wildcard_bind(self):
        cfg = relay_mod.Config(host="0.0.0.0",
                               owner_password_plain="a-long-enough-password")
        with self.assertRaises(SystemExit):
            cfg.check_owner_config()

    def test_rate_limiter(self):
        limiter = relay_mod.RateLimiter({"bucket": (2, 60)})
        self.assertTrue(limiter.allow("bucket", "k")[0])
        self.assertTrue(limiter.allow("bucket", "k")[0])
        allowed, retry = limiter.allow("bucket", "k")
        self.assertFalse(allowed)
        self.assertGreater(retry, 0)
        self.assertTrue(limiter.allow("bucket", "other")[0])


    def test_client_ip_forwarded_only_from_trusted_peer(self):
        resolve = relay_mod.resolve_client_ip
        spoof = {"X-Forwarded-For": "1.2.3.4", "X-Real-IP": "1.2.3.4"}
        # Untrusted direct peer: forwarded headers ignored entirely.
        self.assertEqual(resolve("203.0.113.9", spoof, True), "203.0.113.9")
        # trust_proxy off: ignored even from loopback.
        self.assertEqual(resolve("127.0.0.1", spoof, False), "127.0.0.1")
        # Loopback proxy that appends the real client: a client-prepended
        # spoof entry is skipped, rightmost untrusted hop wins.
        headers = {"X-Forwarded-For": "1.2.3.4, 198.51.100.7"}
        self.assertEqual(resolve("127.0.0.1", headers, True), "198.51.100.7")
        # Trusted proxy CIDR chain: trusted hops on the right are skipped.
        headers = {"X-Forwarded-For": "1.2.3.4, 198.51.100.7, 172.18.0.2"}
        self.assertEqual(
            resolve("172.18.0.3", headers, True, ("172.18.0.0/16",)),
            "198.51.100.7")
        # Same chain from an untrusted peer is ignored.
        self.assertEqual(
            resolve("203.0.113.9", headers, True, ("172.18.0.0/16",)),
            "203.0.113.9")
        # X-Real-IP only as fallback (no XFF), only from trusted peer.
        self.assertEqual(
            resolve("127.0.0.1", {"X-Real-IP": "198.51.100.8"}, True),
            "198.51.100.8")
        self.assertEqual(
            resolve("127.0.0.1",
                    {"X-Forwarded-For": "198.51.100.7",
                     "X-Real-IP": "1.2.3.4"}, True),
            "198.51.100.7")
        # Malformed chain falls back to the peer, never to a guess.
        self.assertEqual(
            resolve("127.0.0.1", {"X-Forwarded-For": "garbage"}, True),
            "127.0.0.1")
        # Forwarded proto likewise.
        proto = relay_mod.resolve_forwarded_proto
        self.assertEqual(
            proto("203.0.113.9", {"X-Forwarded-Proto": "https"}, True), "")
        self.assertEqual(
            proto("127.0.0.1", {"X-Forwarded-Proto": "https"}, True),
            "https")
        self.assertEqual(
            proto("127.0.0.1", {"X-Forwarded-Proto": "https, http"}, True),
            "http")

    def test_public_url_required_beyond_loopback(self):
        strong = self._fake_hash()
        # Non-loopback bind without public URL: refused (Host poisoning).
        with self.assertRaises(SystemExit):
            relay_mod.Config(host="0.0.0.0",
                             owner_password_hash=strong).check_owner_config()
        # Trusted proxy without public URL: refused.
        with self.assertRaises(SystemExit):
            relay_mod.Config(trust_proxy=True,
                             owner_password_hash=strong).check_owner_config()
        # Public URL that is itself loopback in those deployments: refused.
        with self.assertRaises(SystemExit):
            relay_mod.Config(
                host="0.0.0.0", owner_password_hash=strong,
                public_url="https://127.0.0.1:8443").check_owner_config()
        # Proper deployment passes.
        relay_mod.Config(
            host="0.0.0.0", owner_password_hash=strong, trust_proxy=True,
            trusted_proxies=("172.18.0.0/16",),
            public_url="https://relay.example.com").check_owner_config()
        # Bogus trusted-proxy entry refused at startup.
        with self.assertRaises(SystemExit):
            relay_mod.Config(
                trust_proxy=True, owner_password_hash=strong,
                trusted_proxies=("not-a-cidr",),
                public_url="https://relay.example.com").check_owner_config()

    def test_insecure_cookies_refused_beyond_loopback(self):
        strong = self._fake_hash()
        with self.assertRaises(SystemExit):
            relay_mod.Config(
                host="0.0.0.0", owner_password_hash=strong,
                public_url="https://relay.example.com",
                cookie_secure=False).check_owner_config()
        with self.assertRaises(SystemExit):
            relay_mod.Config(
                trust_proxy=True, owner_password_hash=strong,
                public_url="https://relay.example.com",
                cookie_secure=False).check_owner_config()
        # Loopback dev may still drop Secure.
        relay_mod.Config(owner_password_plain="a-long-enough-password",
                         cookie_secure=False).check_owner_config()

    def _spin_server(self, **overrides):
        tmp = tempfile.TemporaryDirectory()
        root = Path(tmp.name)
        config = relay_mod.Config(
            host="127.0.0.1", port=0,
            state_file=str(root / "state.json"),
            audit_file=str(root / "audit.jsonl"),
            owner_password_hash=self._fake_hash(),
            rate_limits={k: (10_000, 60)
                         for k in relay_mod.Config().rate_limits},
            **overrides)
        server = relay_mod.make_server(config)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server, server.server_address[1]

    def test_header_timeout_closes_slow_loris(self):
        _, port = self._spin_server(header_timeout=0.3)
        sock = socket.create_connection(("127.0.0.1", port), timeout=5)
        try:
            sock.sendall(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n")
            sock.settimeout(5)
            started = time.time()
            data = sock.recv(4096)  # server must close, not wait 75s
            self.assertEqual(data, b"")
            self.assertLess(time.time() - started, 4)
        finally:
            sock.close()

    def test_thread_cap_rejects_excess_connections(self):
        _, port = self._spin_server(max_concurrent_requests=1,
                                    header_timeout=10)
        hold = socket.create_connection(("127.0.0.1", port), timeout=5)
        try:
            hold.sendall(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n")
            time.sleep(0.3)  # the one handler thread is occupied
            client = Client(port)
            status, _, _, _ = client.request("GET", "/healthz")
            self.assertEqual(status, 503)
        finally:
            hold.close()
        # Once the slot frees, requests succeed again.
        deadline = time.time() + 5
        while True:
            client = Client(port)
            status, _, _, body = client.request("GET", "/healthz")
            if status == 200:
                break
            self.assertLess(time.time(), deadline)
            time.sleep(0.1)
        self.assertEqual(body, {"status": "ok"})

    def test_cancel_device_fails_queued_commands(self):
        queue = relay_mod.CommandQueue()
        cmd = relay_mod.Command(
            command_id="c1", device_id="pc", nonce="n1",
            method="tools/list", params={}, tool_name="",
            created=relay_mod.now(), expires=relay_mod.now() + 60)
        queue.enqueue(cmd)
        self.assertEqual(queue.cancel_device("pc", "revoked"), 1)
        self.assertTrue(cmd.answered)
        self.assertIsNone(queue.poll("pc", 0))


if __name__ == "__main__":
    unittest.main()
