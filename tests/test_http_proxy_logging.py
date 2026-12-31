"""What the log says about HTTP target connections, and what it must never say.

Every node here runs with `--debug`, as all test nodes do, so "never logged"
means not even at debug level.
"""

import socket
import ssl
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from uuid import uuid4

import pytest
import requests
import urllib3
from websocket import create_connection

from .api_client import admin_client, sdk
from .conftest import ProcessManager
from .util import alloc_port, wait_port

urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)

# Each is distinctive, so that finding it anywhere in the log can only mean
# that it was logged.
PASSWORD = "s3cret-password-7f3a"
TARGET_PASSWORD = "s3cret-target-password-7f3a"
COOKIE_SECRET = "s3cret-cookie-7f3a"
QUERY_SECRET = "s3cret-query-7f3a"
BEARER_SECRET = "s3cret-bearer-7f3a"
BODY_SECRET = "s3cret-body-7f3a"
MESSAGE_SECRET = "s3cret-message-7f3a"
BAD_TICKET = "s3cret-ticket-7f3a"

BIG_SIZE = 128 * 65536
SESSION_COOKIE = "warpgate-http-session"


@dataclass
class Gateway:
    url: str
    port: int
    log_path: Path

    def log(self) -> str:
        return self.log_path.read_text(errors="replace")

    def line(self, *needles: str, timeout: float = 10) -> str:
        """The first log line holding every needle. A line about a response or a
        WebSocket is written after the client already has it, hence the wait."""
        deadline = time.monotonic() + timeout
        while True:
            for line in self.log().splitlines():
                if all(needle in line for needle in needles):
                    return line
            assert time.monotonic() < deadline, f"no log line with {needles}"
            time.sleep(0.2)


@dataclass
class Account:
    username: str
    role_id: object


@pytest.fixture(scope="module")
def gateway(processes: ProcessManager, tmp_path_factory):
    log_path = tmp_path_factory.mktemp("proxy-logging") / "warpgate.log"
    # A file, not a pipe: nothing drains a pipe while the tests run
    with log_path.open("w") as log_file:
        wg = processes.start_wg(stdout=log_file, stderr=subprocess.STDOUT)
        wait_port(wg.http_port, for_process=wg.process, recv=False)
        yield Gateway(f"https://localhost:{wg.http_port}", wg.http_port, log_path)


@pytest.fixture(scope="module")
def account(gateway):
    with admin_client(gateway.url) as api:
        role = api.create_role(sdk.RoleDataRequest(name=f"role-{uuid4()}"))
        user = api.create_user(sdk.CreateUserRequest(username=f"user-{uuid4()}"))
        api.create_password_credential(
            user.id, sdk.NewPasswordCredential(password=PASSWORD)
        )
        api.add_user_role(user.id, role.id)
    return Account(user.username, role.id)


@pytest.fixture(scope="module")
def app_port():
    from flask import Flask, Response, redirect
    from flask_sock import Sock

    app = Flask(__name__)
    # Through the proxy the browser's Origin never matches this server's Host
    app.config["SOCK_SERVER_OPTIONS"] = {"cors_allowed_origins": ["*"]}
    sock = Sock(app)
    port = alloc_port()

    @app.route("/cookie")
    def cookie():
        response = Response("ok")
        response.set_cookie("app", COOKIE_SECRET, domain="internal.example")
        return response

    @app.route("/redirect-home")
    def redirect_home():
        return redirect(f"http://localhost:{port}/landing?code={QUERY_SECRET}#/done")

    @app.route("/broken")
    def broken():
        return Response("broken", status=500)

    @app.route("/big")
    def big():
        def chunks():
            for _ in range(128):
                yield b"x" * 65536

        return Response(chunks(), mimetype="application/octet-stream")

    @sock.route("/socket")
    def echo_socket(ws):
        while True:
            ws.send(ws.receive())

    @app.route("/", defaults={"path": ""}, methods=["GET", "POST"])
    @app.route("/<path:path>", methods=["GET", "POST"])
    def anything(path):
        return Response("ok")

    threading.Thread(
        target=lambda: app.run(port=port, load_dotenv=False), daemon=True
    ).start()
    wait_port(port, recv=False)
    return port


@pytest.fixture
def silent_port():
    """Accepts connections and never says anything"""
    server = socket.socket()
    server.bind(("127.0.0.1", 0))
    server.listen(8)
    held = []

    def accept():
        while True:
            try:
                connection, _ = server.accept()
            except OSError:
                return
            held.append(connection)

    threading.Thread(target=accept, daemon=True).start()
    yield server.getsockname()[1]
    server.close()
    for connection in held:
        connection.close()


def add_target(
    gateway, account, url, tls=sdk.TlsMode.DISABLED, verify=True, granted=True
):
    with admin_client(gateway.url) as api:
        target = api.create_target(
            sdk.TargetDataRequest(
                name=f"target-{uuid4()}",
                require_approval=False,
                ticket_requests_disabled=False,
                ticket_require_approval=False,
                options=sdk.TargetOptions(
                    sdk.TargetOptionsTargetHTTPOptions(
                        kind="Http",
                        headers={},
                        url=url,
                        tls=sdk.Tls(mode=tls, verify=verify),
                    )
                ),
            )
        )
        if granted:
            api.add_target_role(target.id, account.role_id)
    return target


def sign_in(gateway, account) -> requests.Session:
    session = requests.Session()
    session.verify = False
    response = session.post(
        f"{gateway.url}/@warpgate/api/auth/login",
        json={"username": account.username, "password": PASSWORD},
    )
    assert response.status_code // 100 == 2, response.text
    return session


def open_path(session, gateway, target, path, **kwargs) -> requests.Response:
    separator = "&" if "?" in path else "?"
    kwargs.setdefault("allow_redirects", False)
    kwargs.setdefault("timeout", 60)
    return session.get(
        f"{gateway.url}{path}{separator}warpgate-target={target.name}", **kwargs
    )


class TestHTTPProxyLogging:
    @pytest.mark.parametrize(
        "case, stage, reason",
        [
            ("refused", "connect", "The target refused the connection"),
            ("dns", "resolve", "The target's address could not be resolved"),
            ("certificate", "tls", "The target's TLS certificate was not accepted"),
        ],
    )
    def test_an_unreachable_target_is_named(
        self, gateway, account, case, stage, reason
    ):
        url, tls = {
            "refused": (f"http://localhost:{alloc_port()}", sdk.TlsMode.DISABLED),
            "dns": ("http://no-such-host.invalid", sdk.TlsMode.DISABLED),
            # The gateway's own certificate is self-signed
            "certificate": (f"https://localhost:{gateway.port}", sdk.TlsMode.REQUIRED),
        }[case]
        target = add_target(gateway, account, url, tls)
        session = sign_in(gateway, account)

        response = open_path(session, gateway, target, "/")

        assert response.status_code == 502, response.text
        assert reason in response.text
        # Nothing internal in what the user sees
        assert "localhost" not in response.text
        assert "invalid" not in response.text
        line = gateway.line("HTTP target request failed", f"target={target.name}")
        assert " WARN " in line
        assert f'stage="{stage}"' in line
        assert account.username in line
        reference = response.text.split("reference: ")[1].split(")")[0]
        assert reference in line

    def test_a_silent_target_times_out(self, gateway, account, silent_port):
        target = add_target(
            gateway,
            account,
            f"https://127.0.0.1:{silent_port}",
            sdk.TlsMode.REQUIRED,
        )
        session = sign_in(gateway, account)

        started = time.monotonic()
        response = open_path(session, gateway, target, "/")

        assert response.status_code == 504, response.text
        assert "timed out" in response.text
        assert time.monotonic() - started < 50
        line = gateway.line("HTTP target request failed", f"target={target.name}")
        assert 'stage="connect"' in line

    def test_a_server_error_from_the_target_is_a_warning(
        self, gateway, account, app_port
    ):
        target = add_target(gateway, account, f"http://localhost:{app_port}")
        session = sign_in(gateway, account)

        assert open_path(session, gateway, target, "/broken").status_code == 500

        line = gateway.line("server error", f"target={target.name}")
        assert " WARN " in line
        assert 'stage="target_response"' in line

    def test_a_large_download_is_one_debug_line(self, gateway, account, app_port):
        target = add_target(gateway, account, f"http://localhost:{app_port}")
        session = sign_in(gateway, account)

        response = open_path(session, gateway, target, "/big")

        assert len(response.content) == BIG_SIZE
        line = gateway.line("HTTP request", "path=/big", f"bytes={BIG_SIZE}")
        assert "DEBUG" in line
        for line in gateway.log().splitlines():
            if "path=/big" in line:
                assert " INFO " not in line and " WARN " not in line, line

    def test_a_websocket_is_logged_when_it_opens_and_closes(
        self, gateway, account, app_port
    ):
        target = add_target(gateway, account, f"http://localhost:{app_port}")
        session = sign_in(gateway, account)
        cookie = "; ".join(f"{k}={v}" for k, v in session.cookies.get_dict().items())

        ws = create_connection(
            f"wss://localhost:{gateway.port}/socket?warpgate-target={target.name}",
            cookie=cookie,
            sslopt={"cert_reqs": ssl.CERT_NONE},
        )
        ws.send(MESSAGE_SECRET)
        assert ws.recv() == MESSAGE_SECRET
        ws.close()

        opened = gateway.line("WebSocket opened", f"target={target.name}")
        assert " INFO " in opened
        closed = gateway.line("WebSocket closed", f"target={target.name}")
        assert " INFO " in closed
        assert "closed by the client" in closed
        assert f"bytes_from_client={len(MESSAGE_SECRET)}" in closed
        assert account.username in closed
        assert MESSAGE_SECRET not in gateway.log()

    def test_a_redirect_to_the_target_stays_on_warpgate(
        self, gateway, account, app_port
    ):
        # A password in the target's URL used to stop the rewrite
        target = add_target(
            gateway,
            account,
            f"http://user:{TARGET_PASSWORD}@localhost:{app_port}",
        )
        session = sign_in(gateway, account)

        response = open_path(session, gateway, target, "/redirect-home")

        assert response.headers["location"] == f"/landing?code={QUERY_SECRET}#/done"
        log = gateway.log()
        assert QUERY_SECRET not in log
        assert TARGET_PASSWORD not in log

    def test_cookie_domains(self, gateway, account, app_port):
        target = add_target(gateway, account, f"http://localhost:{app_port}")
        session = sign_in(gateway, account)

        response = open_path(session, gateway, target, "/cookie")

        set_cookie = response.headers["set-cookie"]
        assert COOKIE_SECRET in set_cookie
        assert "internal.example" not in set_cookie

        # The session cookie on a host that `external_host` does not cover
        value = session.cookies.get_dict()[SESSION_COOKIE]
        response = requests.get(
            f"{gateway.url}/?warpgate-target={target.name}",
            headers={
                "Host": "elsewhere.example",
                "Cookie": f"{SESSION_COOKIE}={value}",
            },
            verify=False,
            allow_redirects=False,
            timeout=10,
        )
        assert response.status_code != 200
        line = gateway.line("Session cookie rejected", "elsewhere.example")
        assert value not in line

    def test_a_refusal_says_who_what_and_why(self, gateway, account, app_port):
        target = add_target(
            gateway, account, f"http://localhost:{app_port}", granted=False
        )
        session = sign_in(gateway, account)

        response = open_path(session, gateway, target, "/private")

        assert response.status_code == 307
        line = gateway.line("HTTP access refused", f"target={target.name}")
        assert " INFO " in line
        assert "path=/private" in line
        assert 'stage="authorization"' in line
        assert "the user has no access to this target" in line
        assert account.username in line
        assert "client_ip=" in line

    def test_no_sign_in_state_is_not_a_warning(self, gateway):
        response = requests.get(
            f"{gateway.url}/@warpgate/api/auth/state", verify=False, timeout=10
        )

        assert response.status_code == 404
        line = gateway.line("path=/@warpgate/api/auth/state", "status=404")
        assert "DEBUG" in line

    def test_a_bad_ticket_names_the_client(self, gateway):
        requests.get(
            f"{gateway.url}/",
            headers={"Authorization": f"Warpgate {BAD_TICKET}"},
            verify=False,
            allow_redirects=False,
            timeout=10,
        )

        line = gateway.line("Ticket not found")
        assert "client_ip=" in line
        assert BAD_TICKET not in gateway.log()

    # Last, so that the log holds everything the tests above did
    def test_no_secret_reaches_the_log(self, gateway, account, app_port):
        target = add_target(
            gateway,
            account,
            f"http://user:{TARGET_PASSWORD}@localhost:{app_port}",
        )
        session = sign_in(gateway, account)
        session_value = session.cookies.get_dict()[SESSION_COOKIE]
        with admin_client(gateway.url) as api:
            ticket = api.create_ticket(
                sdk.CreateTicketRequest(
                    target_name=target.name, username=account.username
                )
            ).secret

        session.post(
            f"{gateway.url}/form?token={QUERY_SECRET}&warpgate-target={target.name}",
            data={"field": BODY_SECRET},
            headers={"Authorization": f"Bearer {BEARER_SECRET}"},
            timeout=30,
        )
        session.cookies.set("app", COOKIE_SECRET)
        open_path(session, gateway, target, f"/page?code={QUERY_SECRET}")
        requests.get(
            f"{gateway.url}/by-header",
            headers={"Authorization": f"Warpgate {ticket}"},
            verify=False,
            allow_redirects=False,
            timeout=30,
        )
        requests.get(
            f"{gateway.url}/by-query?warpgate-ticket={ticket}",
            verify=False,
            allow_redirects=False,
            timeout=30,
        )
        # The last of these lines is written after its response
        gateway.line("HTTP request", "path=/by-query", "bytes=")

        log = gateway.log()
        for secret in [
            PASSWORD,
            TARGET_PASSWORD,
            COOKIE_SECRET,
            QUERY_SECRET,
            BEARER_SECRET,
            BODY_SECRET,
            session_value,
            ticket,
        ]:
            found = [line for line in log.splitlines() if secret in line]
            assert not found, f"{secret!r} was logged: {found[:3]}"
