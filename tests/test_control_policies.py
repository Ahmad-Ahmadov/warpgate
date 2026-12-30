"""Command and query control, end to end: what a connection may do is enforced by the server on
the connection itself, so neither a native client nor the browser terminal can get around it.

What one rule set allows and how several policies combine are unit-tested in
`warpgate-common/src/control_rules.rs` and `warpgate-core/src/control_policy.rs`.
"""

import base64
import json
import os
import socket
import subprocess
import time
from contextlib import contextmanager
from uuid import uuid4

import paramiko
import pytest
import requests

from .api_client import admin_client, sdk
from .approval_util import wait_for_pending_approval
from .conftest import ProcessManager, WarpgateProcess
from .test_access_control import common_args
from .test_access_policies import _policy as _access_policy
from .test_access_policies import _rules as _access_rules
from .test_api import (
    _audited,
    _create_admin_role,
    _create_user_api_token,
    _create_user_with_role,
    _ssh_target_request,
    make_limited_admin_role_payload,
)
from .test_ssh_menu_approval import (
    _create_menu_target,
    _start_menu_client,
    _wait_for_menu,
)
from .test_ssh_proto import setup_user_and_target
from .test_web_ssh import _create_session, _open_stream, _wait_for_phase, _web_ssh_login
from .util import (
    alloc_port,
    mysql_client_opts,
    mysql_client_ssl_opt,
    wait_mysql_port,
    wait_port,
)


@pytest.fixture(scope="module")
def ssh_server(processes, wg_c_ed25519_pubkey):
    port = processes.start_ssh_server(
        trusted_keys=[wg_c_ed25519_pubkey.read_text()],
        extra_config="AcceptEnv WG_TEST",
    )
    wait_port(port)
    return port


def _rules(**kwargs):
    """Rules that allow only what is named."""
    kwargs.setdefault("exec", sdk.SshExecControl())
    kwargs.setdefault("forwarding", sdk.SshForwardingControl())
    return sdk.SshControlRules(**kwargs)


def _commands(*commands):
    return sdk.SshExecControl(mode=sdk.SshExecMode.LIST, commands=list(commands))


def _any_command():
    return sdk.SshExecControl(mode=sdk.SshExecMode.ANY)


def _policy(api, rules, name=None, mode=sdk.ControlPolicyMode.ENFORCE, **scope):
    return api.create_control_policy(
        sdk.ControlPolicyDataRequest(
            name=name or f"control-{uuid4()}", mode=mode, ssh=rules, **scope
        )
    )


def _database_rules(**kwargs):
    """Reading only, unless told otherwise."""
    kwargs.setdefault("read_only", True)
    kwargs.setdefault(
        "statements", [sdk.SqlStatementKind.SELECT, sdk.SqlStatementKind.SHOW]
    )
    kwargs.setdefault("functions", sdk.SqlFunctionControl())
    kwargs.setdefault("tables", sdk.SqlTableControl())
    return sdk.DatabaseControlRules(**kwargs)


def _database_policy(api, rules, **scope):
    return api.create_control_policy(
        sdk.ControlPolicyDataRequest(
            name=f"control-{uuid4()}",
            kind=sdk.ControlPolicyKind.DATABASE,
            mode=sdk.ControlPolicyMode.ENFORCE,
            database=rules,
            **scope,
        )
    )


def _database_user_and_target(api, options):
    role = api.create_role(sdk.RoleDataRequest(name=f"role-{uuid4()}"))
    user = api.create_user(sdk.CreateUserRequest(username=f"user-{uuid4()}"))
    api.create_password_credential(user.id, sdk.NewPasswordCredential(password="123"))
    api.add_user_role(user.id, role.id)
    target = api.create_target(
        sdk.TargetDataRequest(
            name=f"database-{uuid4()}",
            require_approval=False,
            ticket_requests_disabled=False,
            ticket_require_approval=False,
            options=sdk.TargetOptions(options),
        )
    )
    api.add_target_role(target.id, role.id)
    return user, target


def _database_auth():
    return sdk.DatabaseTargetAuth(
        sdk.DatabaseTargetAuthDatabaseTargetPasswordAuth(
            kind="Password", password="123"
        )
    )


def _setup(processes, wg, key, ssh_port, posix_shell=True):
    # Without a known shell, a command or shell needs unrestricted file transfer.
    return setup_user_and_target(
        processes, wg, key, ssh_port=ssh_port, posix_shell=posix_shell
    )


def _run(processes, wg, user, target, timeout, *command):
    """Run `ssh`, with a command or without one (a shell): exit status, stdout, stderr."""
    client = processes.start_ssh_client(
        f"{user.username}:{target.name}@localhost",
        "-p",
        str(wg.ssh_port),
        *common_args,
        *command,
        password="123",
        stderr=subprocess.PIPE,
    )
    stdout, stderr = client.communicate(timeout=timeout)
    return client.returncode, stdout, stderr


def _connect(wg, user, target):
    transport = paramiko.Transport(("localhost", wg.ssh_port))
    transport.connect(username=f"{user.username}:{target.name}", password="123")
    return transport


class Test:
    def test_policies_are_validated_when_saved(self, shared_wg: WarpgateProcess):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user = api.create_user(sdk.CreateUserRequest(username=f"user-{uuid4()}"))

            def refused(status, **fields):
                fields.setdefault("name", f"control-{uuid4()}")
                with pytest.raises(sdk.ApiException) as error:
                    api.create_control_policy(sdk.ControlPolicyDataRequest(**fields))
                assert error.value.status == status, error.value.body

            # It has to cover something.
            refused(400, ssh=_rules())
            refused(400, ssh=_rules(), user_id=str(uuid4()))
            # A database policy takes database rules, not SSH ones.
            refused(
                400,
                ssh=_rules(),
                kind=sdk.ControlPolicyKind.DATABASE,
                user_id=user.id,
            )
            refused(400, user_id=user.id)
            refused(400, ssh=_rules(exec=_commands()), user_id=user.id)

            name = f"unique-{uuid4()}"
            _policy(api, _rules(), name=name, user_id=user.id)
            refused(409, name=name.upper(), ssh=_rules(), user_id=user.id)

        # A misspelled restriction is refused, not dropped.
        response = requests.post(
            f"{url}/@warpgate/admin/api/control-policies",
            headers={"X-Warpgate-Token": "token-value"},
            json={
                "name": f"control-{uuid4()}",
                "user_id": user.id,
                "ssh": {"exec": {"mode": "any", "denyed": ["reboot"]}, "forwarding": {}},
            },
            verify=False,
        )
        assert response.status_code == 400, response.text

    def test_a_target_group_with_policies_cannot_be_deleted(
        self, shared_wg: WarpgateProcess
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            group = api.create_target_group(
                sdk.TargetGroupDataRequest(name=f"group-{uuid4()}", description="")
            )
            policy = _policy(api, _rules(), target_group_id=group.id)
            with pytest.raises(sdk.ApiException) as error:
                api.delete_target_group(group.id)
            assert error.value.status == 409

            api.delete_control_policy(policy.id)
            api.delete_target_group(group.id)

    def test_moving_a_target_out_of_a_covered_group_needs_the_policy_permission(
        self, shared_wg: WarpgateProcess
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            group = api.create_target_group(
                sdk.TargetGroupDataRequest(name=f"group-{uuid4()}", description="")
            )
            request = _ssh_target_request(f"moved-{uuid4()}")
            request.group_id = group.id
            target = api.create_target(request)
            _policy(api, _rules(), target_group_id=group.id)
            role = _create_admin_role(
                api, make_limited_admin_role_payload(targets_edit=True)
            )
            user = _create_user_with_role(api, role.id)

        request.group_id = None
        token = _create_user_api_token(url, user.username, "123")
        with admin_client(url, token) as limited:
            with pytest.raises(sdk.ApiException) as error:
                limited.update_target(target.id, request)
            assert error.value.status == 403

        # Whoever manages the policies may.
        with admin_client(url) as api:
            api.update_target(target.id, request)

    def test_an_access_group_with_policies_cannot_be_deleted(
        self, shared_wg: WarpgateProcess
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            role = api.create_role(sdk.RoleDataRequest(name=f"role-{uuid4()}"))
            policy = _policy(api, _rules(), role_id=role.id)
            # Its members would silently stop being restricted.
            with pytest.raises(sdk.ApiException) as error:
                api.delete_role(role.id)
            assert error.value.status == 409

            api.delete_control_policy(policy.id)
            api.delete_role(role.id)

    def test_administering_needs_the_access_assignment_permission(
        self, shared_wg: WarpgateProcess
    ):
        url = f"https://localhost:{shared_wg.http_port}"

        def client_of(permission):
            with admin_client(url) as api:
                role = _create_admin_role(
                    api, make_limited_admin_role_payload(**{permission: True})
                )
                user = _create_user_with_role(api, role.id)
            return admin_client(url, _create_user_api_token(url, user.username, "123"))

        with client_of("access_roles_assign") as allowed:
            allowed.list_control_policies()
        with client_of("sessions_view") as denied:
            with pytest.raises(sdk.ApiException) as error:
                denied.list_control_policies()
            assert error.value.status == 403
            with pytest.raises(sdk.ApiException) as error:
                _policy(denied, _rules(), user_id=str(uuid4()))
            assert error.value.status == 403

    def test_a_policy_restricts_only_while_it_applies(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        ls = ("ls", "/bin/sh")

        status, stdout, _ = _run(processes, shared_wg, user, target, timeout, *ls)
        assert (status, stdout) == (0, b"/bin/sh\n")

        with admin_client(url) as api:
            policy = _policy(api, _rules(), user_id=user.id, target_id=target.id)
            status, stdout, stderr = _run(
                processes, shared_wg, user, target, timeout, *ls
            )
            assert (status, stdout) == (126, b"")
            assert policy.name.encode() in stderr, stderr

            api.delete_control_policy(policy.id)
            status, stdout, _ = _run(processes, shared_wg, user, target, timeout, *ls)
            assert (status, stdout) == (0, b"/bin/sh\n")

    def test_only_listed_commands_run_and_the_shell_is_refused(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        with admin_client(url) as api:
            policy = _policy(api, _rules(exec=_commands("ls /bin/sh")), user_id=user.id)

            status, stdout, _ = _run(
                processes, shared_wg, user, target, timeout, "ls", "/bin/sh"
            )
            assert (status, stdout) == (0, b"/bin/sh\n")

            for other in ["ls /bin/busybox", "ls /bin/sh; id", "ls  /bin/sh"]:
                status, stdout, _ = _run(
                    processes, shared_wg, user, target, timeout, other
                )
                assert (status, stdout) == (126, b""), other

            status, stdout, stderr = _run(processes, shared_wg, user, target, timeout)
            assert (status, stdout) == (126, b"")
            assert b"interactive shell" in stderr, stderr

            # Audited, and without the command lines. Counted by kind: some clients
            # also send environment variables unasked, which are refused too.
            refused = {"_type": "CommandControlRefused1", "policy_name": policy.name}
            entries = _audited(api, 3, request="exec", **refused)
            assert len(entries) == 3
            assert "busybox" not in json.dumps(entries)
            assert len(_audited(api, 1, request="shell", **refused)) == 1

    def test_a_restricted_console_runs_only_allowed_commands(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        with admin_client(url) as api:
            rules = _rules(console=True, exec=_commands("ls /bin/sh"))
            policy = _policy(api, rules, user_id=user.id)

            # No terminal: the lines piped in run one by one.
            client = processes.start_ssh_client(
                f"{user.username}:{target.name}@localhost",
                "-p",
                str(shared_wg.ssh_port),
                "-T",
                *common_args,
                password="123",
                stderr=subprocess.PIPE,
            )
            stdout, stderr = client.communicate(
                b"ls /bin/sh\nid\nexit\n", timeout=timeout
            )
            assert (client.returncode, stdout) == (126, b"/bin/sh\n"), stderr
            assert policy.name.encode() in stderr, stderr

    def test_the_restricted_shell_moves_only_into_listed_directories(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        with admin_client(url) as api:
            rules = _rules(
                console=True,
                console_directories=["/usr"],
                exec=_commands("pwd"),
            )
            policy = _policy(api, rules, user_id=user.id)

            client = processes.start_ssh_client(
                f"{user.username}:{target.name}@localhost",
                "-p",
                str(shared_wg.ssh_port),
                "-T",
                *common_args,
                password="123",
                stderr=subprocess.PIPE,
            )
            # `..` and a path outside are refused, and nothing has moved.
            stdout, stderr = client.communicate(
                b"cd /usr/share\npwd\ncd /etc\ncd ../..\npwd\ncd\ncd -\npwd\nexit\n",
                timeout=timeout,
            )
            assert (client.returncode, stdout) == (0, b"/usr/share\n" * 3), stderr
            assert policy.name.encode() in stderr, stderr
            entries = _audited(
                api,
                2,
                _type="CommandControlRefused1",
                policy_name=policy.name,
                request="cd",
            )
            assert len(entries) == 2

    def test_a_command_has_to_be_allowed_by_every_policy(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        with admin_client(url) as api:
            # A role of this user's own: a default one would restrict other tests too.
            role = api.create_role(sdk.RoleDataRequest(name=f"role-{uuid4()}"))
            api.add_user_role(user.id, role.id)
            _policy(
                api,
                _rules(exec=_commands("ls /bin/sh", "ls /bin/busybox")),
                role_id=role.id,
            )
            _policy(api, _rules(exec=_commands("ls /bin/sh")), target_id=target.id)

            status, _, _ = _run(
                processes, shared_wg, user, target, timeout, "ls", "/bin/sh"
            )
            assert status == 0
            status, _, _ = _run(
                processes, shared_wg, user, target, timeout, "ls", "/bin/busybox"
            )
            assert status == 126

    def test_monitor_mode_records_and_lets_through(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        with admin_client(url) as api:
            policy = _policy(
                api, _rules(), mode=sdk.ControlPolicyMode.MONITOR, user_id=user.id
            )

            status, stdout, _ = _run(
                processes, shared_wg, user, target, timeout, "ls", "/bin/sh"
            )
            assert (status, stdout) == (0, b"/bin/sh\n")
            entries = _audited(
                api,
                1,
                _type="CommandControlMonitored1",
                policy_name=policy.name,
                request="exec",
            )
            assert len(entries) == 1

            evaluation = api.evaluate_control_policies(
                sdk.ControlEvaluationRequest(
                    user_id=user.id,
                    target_id=target.id,
                    request=sdk.SshRequestKind.SHELL,
                )
            )
            assert evaluation.allowed
            assert [(p.name, p.allows) for p in evaluation.policies] == [
                (policy.name, False)
            ]

    def test_sftp_follows_its_own_switch(
        self,
        processes: ProcessManager,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        with admin_client(url) as api:
            policy = _policy(api, _rules(exec=_any_command()), user_id=user.id)

            transport = _connect(shared_wg, user, target)
            try:
                with pytest.raises((EOFError, OSError, paramiko.SSHException)):
                    paramiko.SFTPClient.from_transport(transport)
            finally:
                transport.close()

            api.update_control_policy(
                policy.id,
                sdk.ControlPolicyDataRequest(
                    name=policy.name, ssh=_rules(sftp=True), user_id=user.id
                ),
            )
            transport = _connect(shared_wg, user, target)
            try:
                sftp = paramiko.SFTPClient.from_transport(transport)
                assert "sh" in sftp.listdir("/bin")
            finally:
                transport.close()

    def test_sftp_can_be_held_to_reading_and_to_paths(
        self,
        processes: ProcessManager,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(
            processes, shared_wg, wg_c_ed25519_pubkey, ssh_server, posix_shell=False
        )
        work = f"/tmp/wg-{uuid4().hex}"

        @contextmanager
        def files():
            transport = _connect(shared_wg, user, target)
            try:
                yield paramiko.SFTPClient.from_transport(transport)
            finally:
                transport.close()

        def write(sftp, path, text):
            with sftp.open(path, "w") as file:
                file.write(text)

        def read(sftp, path):
            with sftp.open(path) as file:
                return file.read()

        def refused(call, *args):
            with pytest.raises(IOError):
                call(*args)

        with admin_client(url) as api:
            policy = _policy(api, _rules(sftp=True), user_id=user.id)

            def limit(**limits):
                api.update_control_policy(
                    policy.id,
                    sdk.ControlPolicyDataRequest(
                        name=policy.name,
                        ssh=_rules(sftp=True, **limits),
                        user_id=user.id,
                    ),
                )

            # Set up without limits.
            with files() as sftp:
                for directory in [work, f"{work}/open", f"{work}/closed"]:
                    sftp.mkdir(directory)
                write(sftp, f"{work}/open/a", "a")
                write(sftp, f"{work}/closed/b", "b")
                sftp.symlink(f"{work}/closed/b", f"{work}/open/way-out")
                sftp.symlink(f"{work}/closed", f"{work}/secret")

            limit(sftp_read_only=True)
            with files() as sftp:
                assert read(sftp, f"{work}/open/a") == b"a"
                assert sorted(sftp.listdir(f"{work}/open")) == ["a", "way-out"]
                refused(write, sftp, f"{work}/open/new", "n")
                refused(sftp.remove, f"{work}/open/a")
                refused(sftp.rename, f"{work}/open/a", f"{work}/open/c")
                refused(sftp.mkdir, f"{work}/open/d")
                refused(sftp.chmod, f"{work}/open/a", 0o777)
                refused(sftp.symlink, "/etc", f"{work}/open/etc")
                # The channel is still good after all that.
                assert read(sftp, f"{work}/open/a") == b"a"

            limit(sftp_paths=[f"{work}/open"])
            with files() as sftp:
                write(sftp, f"{work}/open/new", "n")
                assert read(sftp, f"{work}/open/new") == b"n"
                sftp.remove(f"{work}/open/new")
                refused(read, sftp, f"{work}/closed/b")
                # A link is judged by where it leads, and so is "..".
                refused(read, sftp, f"{work}/open/way-out")
                refused(read, sftp, f"{work}/open/../closed/b")
                refused(sftp.rename, f"{work}/open/a", f"{work}/closed/a")
                refused(sftp.listdir, "/etc")
                # Relative to the home directory.
                refused(read, sftp, ".profile")
                assert read(sftp, f"{work}/open/a") == b"a"

            # A denied path that goes through a link denies what it leads to.
            limit(sftp_denied_paths=[f"{work}/secret"])
            with files() as sftp:
                refused(read, sftp, f"{work}/closed/b")
                refused(read, sftp, f"{work}/secret/b")
                assert read(sftp, f"{work}/open/a") == b"a"
                # A link is not moved: from elsewhere it would lead somewhere else.
                refused(sftp.rename, f"{work}/open/way-out", f"{work}/open/moved")

            # A terminal asked for first does not reach the file server.
            transport = _connect(shared_wg, user, target)
            try:
                channel = transport.open_session()
                channel.get_pty()
                channel.invoke_subsystem("sftp")
                sftp = paramiko.SFTPClient(channel)
                assert read(sftp, f"{work}/open/a") == b"a"
            finally:
                transport.close()

            # An account not known to have a shell could be one forced to serve files,
            # which would take SFTP on a command channel, past the limits.
            limit(sftp_read_only=True, exec=_any_command())
            transport = _connect(shared_wg, user, target)
            try:
                channel = transport.open_session()
                channel.exec_command("echo unchecked")
                assert channel.makefile("rb").read() == b""
            finally:
                transport.close()

            entries = _audited(
                api,
                1,
                _type="CommandControlRefused1",
                policy_name=policy.name,
                request="sftp",
            )
            assert entries

    def test_forwarding_is_refused_until_it_is_allowed(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)

        def open_local(transport):
            return transport.open_channel(
                "direct-tcpip", ("localhost", 22), ("127.0.0.1", 0), timeout=timeout
            )

        # A named port: the gateway does not report one it chose itself.
        remote_port = alloc_port()

        with admin_client(url) as api:
            policy = _policy(api, _rules(), user_id=user.id)

            transport = _connect(shared_wg, user, target)
            try:
                with pytest.raises(paramiko.ChannelException) as refused:
                    open_local(transport)
                # SSH_OPEN_ADMINISTRATIVELY_PROHIBITED
                assert refused.value.code == 1
                with pytest.raises(paramiko.SSHException):
                    transport.request_port_forward("127.0.0.1", remote_port)
            finally:
                transport.close()

            api.update_control_policy(
                policy.id,
                sdk.ControlPolicyDataRequest(
                    name=policy.name,
                    ssh=_rules(
                        forwarding=sdk.SshForwardingControl(local=True, remote=True)
                    ),
                    user_id=user.id,
                ),
            )
            transport = _connect(shared_wg, user, target)
            try:
                channel = open_local(transport)
                channel.settimeout(timeout)
                assert channel.recv(4) == b"SSH-"
                transport.request_port_forward("127.0.0.1", remote_port)
            finally:
                transport.close()

    def test_only_listed_environment_variables_reach_the_target(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)

        def printed():
            transport = _connect(shared_wg, user, target)
            try:
                channel = transport.open_session(timeout=timeout)
                channel.settimeout(timeout)
                channel.set_environment_variable("WG_TEST", "passed")
                channel.exec_command("echo -n $WG_TEST")
                return channel.makefile("rb").read()
            finally:
                transport.close()

        with admin_client(url) as api:
            policy = _policy(api, _rules(exec=_any_command()), user_id=user.id)
            assert printed() == b""

            api.update_control_policy(
                policy.id,
                sdk.ControlPolicyDataRequest(
                    name=policy.name,
                    ssh=_rules(exec=_any_command(), env=["WG_*"]),
                    user_id=user.id,
                ),
            )
            assert printed() == b"passed"

    def test_restrictions_hold_for_a_request_waiting_for_approval(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        with admin_client(url) as api:
            _access_policy(
                api,
                _access_rules(
                    sdk.AccessRuleAction.REQUIRE_APPROVAL,
                    request_expiry_seconds=120,
                    valid_for_seconds=120,
                ),
                user_id=user.id,
                target_id=target.id,
            )
            _policy(api, _rules(), user_id=user.id)

            # The command is sent while the connection is still held.
            client = processes.start_ssh_client(
                f"{user.username}:{target.name}@localhost",
                "-p",
                str(shared_wg.ssh_port),
                *common_args,
                "ls",
                "/bin/sh",
                password="123",
                stderr=subprocess.PIPE,
            )
            pending = wait_for_pending_approval(api, target.name, user.username)
            api.approve_session(
                pending.id,
                sdk.ApproveSessionRequest(
                    scope=sdk.ApprovalScope.ALLTARGETS, target=pending.target
                ),
            )
            stdout, _ = client.communicate(timeout=timeout)
            assert (client.returncode, stdout) == (126, b"")

    def test_the_browser_terminal_is_held_to_the_same_rules(
        self,
        processes: ProcessManager,
        timeout,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url, http, user, target = _web_ssh_login(
            processes, wg_c_ed25519_pubkey, shared_wg
        )
        with admin_client(url) as api:
            policy = _policy(api, _rules(), user_id=user.id)

        session_id = _create_session(url, http, target)
        ws = _open_stream(shared_wg, http, session_id)
        try:
            ws.settimeout(timeout)
            deadline = time.time() + timeout
            _wait_for_phase(ws, "connected", deadline)
            ws.send(json.dumps({"type": "open_channel", "cols": 80, "rows": 24}))

            notices, closed, output = [], False, b""
            while time.time() < deadline and not (notices and closed):
                message = json.loads(ws.recv())
                if message["type"] == "channel_refused":
                    notices.append(message["message"])
                elif message["type"] == "channel_closed":
                    closed = True
                elif message["type"] == "output":
                    output += base64.b64decode(message["data"])

            assert closed
            assert any(policy.name in notice for notice in notices), notices
            assert output == b""
        finally:
            ws.close()

    def test_a_shell_can_be_allowed_without_commands_or_other_subsystems(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        with admin_client(url) as api:
            _policy(api, _rules(shell=True, sftp=True), user_id=user.id)

            client = processes.start_ssh_client(
                f"{user.username}:{target.name}@localhost",
                "-p",
                str(shared_wg.ssh_port),
                *common_args,
                password="123",
                stderr=subprocess.PIPE,
            )
            stdout, _ = client.communicate(b"echo shell-ok\n", timeout=timeout)
            assert client.returncode == 0
            assert b"shell-ok" in stdout

            status, stdout, _ = _run(
                processes, shared_wg, user, target, timeout, "ls", "/bin/sh"
            )
            assert (status, stdout) == (126, b"")

            status, _, stderr = _run(
                processes, shared_wg, user, target, timeout, "-s", "netconf"
            )
            assert status == 126
            assert b"netconf" in stderr, stderr

    def test_agent_and_x11_forwarding_follow_their_switches(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)

        def session():
            """Ask for both, then print where the target put the agent's socket."""
            transport = _connect(shared_wg, user, target)
            try:
                channel = transport.open_session(timeout=timeout)
                channel.settimeout(timeout)
                channel.request_forward_agent(lambda c: None)
                channel.request_x11(handler=lambda c, a: None)
                channel.exec_command("echo -n $SSH_AUTH_SOCK")
                agent_socket = channel.makefile("rb").read()
                notices = channel.makefile_stderr("rb").read()
                return agent_socket, notices
            finally:
                transport.close()

        with admin_client(url) as api:
            policy = _policy(api, _rules(exec=_any_command()), user_id=user.id)
            # The command still runs; only the forwarding is left out.
            agent_socket, notices = session()
            assert agent_socket == b""
            assert b"SSH agent forwarding" in notices, notices
            assert b"X11 forwarding" in notices, notices

            api.update_control_policy(
                policy.id,
                sdk.ControlPolicyDataRequest(
                    name=policy.name,
                    ssh=_rules(
                        exec=_any_command(),
                        forwarding=sdk.SshForwardingControl(agent=True, x11=True),
                    ),
                    user_id=user.id,
                ),
            )
            agent_socket, notices = session()
            assert agent_socket.startswith(b"/"), agent_socket
            assert b"forwarding" not in notices, notices

    def test_unix_socket_forwarding_is_refused_until_it_is_allowed(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)

        def listen_on_the_target():
            transport = _connect(shared_wg, user, target)
            try:
                return transport.global_request(
                    "streamlocal-forward@openssh.com",
                    (f"/tmp/wg-{uuid4().hex}.sock",),
                    wait=True,
                )
            finally:
                transport.close()

        with admin_client(url) as api:
            policy = _policy(api, _rules(), user_id=user.id)
            assert listen_on_the_target() is None

            # The other direction: a local port forwarded to a socket on the target.
            local_port = alloc_port()
            client = processes.start_ssh_client(
                f"{user.username}:{target.name}@localhost",
                "-p",
                str(shared_wg.ssh_port),
                *common_args,
                "-N",
                "-L",
                f"{local_port}:/tmp/wg-none.sock",
                password="123",
            )
            try:
                wait_port(local_port, recv=False)
                with socket.create_connection(("localhost", local_port)) as forwarded:
                    forwarded.settimeout(timeout)
                    assert forwarded.recv(1) == b""
                refused = _audited(
                    api,
                    1,
                    _type="CommandControlRefused1",
                    policy_name=policy.name,
                    request="local_socket_forward",
                )
                assert refused
            finally:
                client.kill()

            api.update_control_policy(
                policy.id,
                sdk.ControlPolicyDataRequest(
                    name=policy.name,
                    ssh=_rules(forwarding=sdk.SshForwardingControl(socket=True)),
                    user_id=user.id,
                ),
            )
            assert listen_on_the_target() is not None

    def test_a_target_chosen_from_the_menu_is_held_to_the_same_rules(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target, _ = _create_menu_target(
                api, ssh_server, require_approval=False
            )
            policy = _policy(api, _rules(), user_id=user.id)

        # The shell is asked for before there is a target to check it against.
        client = _start_menu_client(processes, shared_wg, user.username)
        try:
            _wait_for_menu(client, target.name, timeout)
            client.stdin.write(b"\r")
            client.stdin.flush()
            client.wait(timeout=timeout)
            assert client.returncode == 126
            stderr = client.stderr.read()
            assert policy.name.encode() in stderr, stderr
        finally:
            client.kill()

    def test_open_sessions_a_policy_covers_can_be_ended(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        user, target = _setup(processes, shared_wg, wg_c_ed25519_pubkey, ssh_server)
        transport = _connect(shared_wg, user, target)
        try:
            channel = transport.open_session(timeout=timeout)
            channel.settimeout(timeout)
            channel.exec_command("echo up; sleep 60")
            assert channel.recv(3) == b"up\n"

            with admin_client(url) as api:
                # A change does not reach the session that is already open.
                policy = _policy(api, _rules(), user_id=user.id)
                preview = api.end_control_policy_sessions(policy.id, dry_run=True)
                assert (preview.sessions, preview.users, preview.ended) == (
                    1,
                    [user.username],
                    False,
                )
                assert transport.is_active()

                assert api.end_control_policy_sessions(policy.id).ended
                deadline = time.time() + timeout
                while transport.is_active():
                    assert time.time() < deadline, "the session was not ended"
                    time.sleep(0.2)
        finally:
            transport.close()

    def test_commands_allowed_by_pattern_are_read_and_forwarded_as_read(
        self,
        processes: ProcessManager,
        timeout,
        ssh_server,
        wg_c_ed25519_pubkey,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        rules = _rules(
            exec=sdk.SshExecControl(
                mode=sdk.SshExecMode.LIST,
                patterns=["echo **", "cat"],
                pipes=True,
                denied_programs=["rm"],
            )
        )
        connections = {}
        with admin_client(url) as api:
            for posix_shell in (True, False):
                user, target = setup_user_and_target(
                    processes,
                    shared_wg,
                    wg_c_ed25519_pubkey,
                    ssh_port=ssh_server,
                    posix_shell=posix_shell,
                )
                _policy(api, rules, user_id=user.id)
                connections[posix_shell] = (user, target)

            user, target = connections[True]
            asked = api.evaluate_control_policies(
                sdk.ControlEvaluationRequest(
                    user_id=user.id,
                    target_id=target.id,
                    request=sdk.SshRequestKind.EXEC,
                    value="echo $HOME",
                )
            )
            assert not asked.allowed
            assert "$" in asked.message

        run = lambda pair, command: _run(
            processes, shared_wg, *pair, timeout, command
        )
        status, stdout, stderr = run(connections[True], "echo   'a  b'  |   cat")
        assert (status, stdout) == (0, b"a  b\n"), stderr

        for command in (
            "echo $(id)",
            "echo a; echo b",
            "echo a > /tmp/x",
            "echo a | rm x",
            "id",
        ):
            status, stdout, _ = run(connections[True], command)
            assert status != 0 and not stdout, command

        # The same rules on a target whose shell is not known.
        status, stdout, _ = run(connections[False], "echo a")
        assert status != 0 and not stdout

    def test_postgres_queries_are_held_to_the_rules(
        self,
        processes: ProcessManager,
        timeout,
        shared_postgres_port,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target = _database_user_and_target(
                api,
                sdk.TargetOptionsTargetPostgresOptions(
                    kind="Postgres",
                    protocol_version=sdk.PostgresProtocolVersion.ENUM_3_DOT_2,
                    host="localhost",
                    port=shared_postgres_port,
                    username="user",
                    auth=_database_auth(),
                    tls=sdk.Tls(mode=sdk.TlsMode.PREFERRED, verify=False),
                ),
            )
        wait_port(shared_wg.postgres_port, recv=False)

        def psql(*queries):
            client = processes.start(
                [
                    "psql",
                    "--user",
                    f"{user.username}#{target.name}",
                    "--host",
                    "127.0.0.1",
                    "--port",
                    str(shared_wg.postgres_port),
                    *[arg for query in queries for arg in ("-c", query)],
                    "db",
                ],
                env={"PGPASSWORD": "123", **os.environ},
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            stdout, stderr = client.communicate(timeout=timeout)
            return client.returncode, stdout, stderr

        # Without a policy, nothing changes.
        status, _, stderr = psql("create temporary table t (i int)")
        assert status == 0, stderr

        with admin_client(url) as api:
            _database_policy(api, _database_rules(), user_id=user.id)
            asked = api.evaluate_sql_control_policies(
                sdk.SqlEvaluationRequest(
                    user_id=user.id, target_id=target.id, sql="drop table tbl"
                )
            )
            assert not asked.allowed

        status, stdout, stderr = psql("select 'marker'")
        assert status == 0 and b"marker" in stdout, stderr

        for query in (
            "drop table tbl",
            "insert into tbl values (1, 'a')",
            "select 1; delete from tbl",
            "select set_config('default_transaction_read_only', 'off', false)",
            "copy tbl to stdout",
        ):
            status, _, stderr = psql(query)
            assert status != 0 and b"does not allow" in stderr, (query, stderr)

        # A refusal leaves the connection usable.
        status, stdout, stderr = psql("drop table tbl", "select 'after'")
        assert b"does not allow" in stderr and b"after" in stdout, stderr

    def test_mysql_queries_are_held_to_the_rules(
        self,
        processes: ProcessManager,
        timeout,
        shared_wg: WarpgateProcess,
    ):
        db_port = processes.start_mysql_server()
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target = _database_user_and_target(
                api,
                sdk.TargetOptionsTargetMySqlOptions(
                    kind="MySql",
                    host="localhost",
                    port=db_port,
                    username="root",
                    auth=_database_auth(),
                    tls=sdk.Tls(mode=sdk.TlsMode.PREFERRED, verify=False),
                ),
            )
            _database_policy(api, _database_rules(databases=["db"]), user_id=user.id)
        wait_mysql_port(db_port)
        wait_port(shared_wg.mysql_port, recv=False)

        def mysql(queries, database="db"):
            client = processes.start(
                [
                    "mysql",
                    "--user",
                    f"{user.username}#{target.name}",
                    "-p123",
                    "--host",
                    "127.0.0.1",
                    "--port",
                    str(shared_wg.mysql_port),
                    # Go on after a refused statement.
                    "--force",
                    *mysql_client_opts,
                    mysql_client_ssl_opt,
                    database,
                ],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            return client.communicate(queries, timeout=timeout)

        stdout, stderr = mysql(b"select 'marker';")
        assert b"marker" in stdout, stderr

        for query in (
            b"drop table `table`;",
            b"insert into `table` values (1, 'a');",
            b"set session transaction read write;",
            b"select * from mysql.user;",
            b"use mysql;",
        ):
            stdout, stderr = mysql(query + b" select 'after';")
            assert b"does not allow" in stderr, (query, stderr)
            # A refusal leaves the connection usable.
            assert b"after" in stdout, (query, stderr)

        stdout, stderr = mysql(b"select 'marker';", database="mysql")
        assert b"marker" not in stdout and b"does not allow" in stderr, stderr
