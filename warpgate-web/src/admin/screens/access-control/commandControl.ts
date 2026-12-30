import {
    type ControlPolicy,
    ControlPolicyKind,
    ControlPolicyMode,
    type DatabaseControlRules,
    SqlCopyMode,
    SqlFunctionMode,
    SqlStatementKind,
    type SshControlRules,
    SshExecMode,
    type Target,
} from 'admin/lib/api'

/** The statement kinds a database policy can allow. */
export const SQL_STATEMENTS: {
    kind: SqlStatementKind
    label: string
    writes: boolean
    hint?: string
}[] = [
    { kind: SqlStatementKind.Select, label: 'Select', writes: false },
    { kind: SqlStatementKind.Show, label: 'Show', writes: false },
    { kind: SqlStatementKind.Explain, label: 'Explain', writes: false },
    {
        kind: SqlStatementKind.Transaction,
        label: 'Transactions',
        writes: false,
        hint: 'BEGIN, COMMIT, ROLLBACK and savepoints.',
    },
    {
        kind: SqlStatementKind.Session,
        label: 'Session settings',
        writes: false,
        hint: 'SET, RESET and USE. Most database clients need this.',
    },
    { kind: SqlStatementKind.Insert, label: 'Insert', writes: true },
    { kind: SqlStatementKind.Update, label: 'Update', writes: true },
    { kind: SqlStatementKind.Delete, label: 'Delete', writes: true },
    {
        kind: SqlStatementKind.Ddl,
        label: 'Schema changes',
        writes: true,
        hint: 'CREATE, ALTER and DROP.',
    },
    {
        kind: SqlStatementKind.Grant,
        label: 'Grant and revoke',
        writes: true,
        hint: 'GRANT and REVOKE. Also needed to change users, roles, ownership or row security.',
    },
    {
        kind: SqlStatementKind.Call,
        label: 'Procedures and code blocks',
        writes: true,
        hint: 'CALL and DO run code that cannot be checked.',
    },
    {
        kind: SqlStatementKind.Maintenance,
        label: 'Maintenance and locks',
        writes: true,
        hint: 'VACUUM, ANALYZE, LOCK and the like.',
    },
]

/** What a new database policy starts from: reading. */
export function defaultDatabaseRules(): DatabaseControlRules {
    return {
        version: 1,
        readOnly: true,
        databases: [],
        statements: [
            SqlStatementKind.Select,
            SqlStatementKind.Show,
            SqlStatementKind.Explain,
            SqlStatementKind.Transaction,
            SqlStatementKind.Session,
        ],
        functions: { mode: SqlFunctionMode.SafeList, extra: [] },
        tables: { deny: [] },
        copy: SqlCopyMode.Deny,
    }
}

export function cloneDatabaseRules(
    rules: DatabaseControlRules,
): DatabaseControlRules {
    return {
        ...rules,
        databases: [...(rules.databases ?? [])],
        statements: [...(rules.statements ?? [])],
        functions: {
            mode: rules.functions.mode ?? SqlFunctionMode.SafeList,
            extra: [...(rules.functions.extra ?? [])],
        },
        tables: { deny: [...(rules.tables.deny ?? [])] },
    }
}

/** What a new SSH policy starts from: signing in works, and nothing else. */
export function defaultSshRules(): SshControlRules {
    return {
        version: 1,
        shell: false,
        console: false,
        consoleDirectories: [],
        exec: {
            mode: SshExecMode.None,
            commands: [],
            denied: [],
            patterns: [],
            deniedPrograms: [],
            pipes: false,
            sequences: false,
            sudo: false,
            scpDownload: false,
            scpUpload: false,
        },
        sftp: false,
        sftpReadOnly: false,
        sftpPaths: [],
        sftpDeniedPaths: [],
        forwarding: {
            local: false,
            remote: false,
            socket: false,
            agent: false,
            x11: false,
        },
        env: [],
    }
}

export function cloneSshRules(rules: SshControlRules): SshControlRules {
    const defaults = defaultSshRules()
    return {
        ...defaults,
        ...rules,
        exec: {
            ...defaults.exec,
            ...rules.exec,
            commands: [...(rules.exec.commands ?? [])],
            denied: [...(rules.exec.denied ?? [])],
            patterns: [...(rules.exec.patterns ?? [])],
            deniedPrograms: [...(rules.exec.deniedPrograms ?? [])],
        },
        consoleDirectories: [...(rules.consoleDirectories ?? [])],
        sftpPaths: [...(rules.sftpPaths ?? [])],
        sftpDeniedPaths: [...(rules.sftpDeniedPaths ?? [])],
        forwarding: { ...defaults.forwarding, ...rules.forwarding },
        env: [...(rules.env ?? [])],
    }
}

/** A starting point for a new policy, for its rules only. */
export interface PolicyTemplate {
    id: string
    label: string
    kind: ControlPolicyKind
    ssh?: () => SshControlRules
    database?: () => DatabaseControlRules
}

export const POLICY_TEMPLATES: PolicyTemplate[] = [
    {
        id: 'sftp-read',
        label: 'SSH: read files over SFTP, nothing else',
        kind: ControlPolicyKind.Ssh,
        ssh: () => ({
            ...defaultSshRules(),
            sftp: true,
            sftpReadOnly: true,
        }),
    },
    {
        id: 'diagnostics',
        label: 'SSH: a few diagnostic commands',
        kind: ControlPolicyKind.Ssh,
        ssh: () => {
            const rules = defaultSshRules()
            rules.exec.mode = SshExecMode.List
            rules.exec.commands = ['uptime', 'df -h', 'free -m', 'uname -a']
            return rules
        },
    },
    {
        id: 'forwarding',
        label: 'SSH: port forwarding only',
        kind: ControlPolicyKind.Ssh,
        ssh: () => {
            const rules = defaultSshRules()
            rules.forwarding.local = true
            return rules
        },
    },
    {
        id: 'database-read',
        label: 'Database: read-only queries',
        kind: ControlPolicyKind.Database,
        database: defaultDatabaseRules,
    },
    {
        id: 'database-data',
        label: 'Database: change data, not structure',
        kind: ControlPolicyKind.Database,
        database: () => {
            const rules = defaultDatabaseRules()
            rules.readOnly = false
            rules.statements = [
                ...(rules.statements ?? []),
                SqlStatementKind.Insert,
                SqlStatementKind.Update,
                SqlStatementKind.Delete,
            ]
            return rules
        },
    },
]

/**
 * One entry per line. The server refuses entries that start or end with a
 * space, so spaces around a line are dropped, as are empty lines.
 */
export function linesToList(text: string): string[] {
    return text
        .split('\n')
        .map(line => line.trim())
        .filter(line => line !== '')
}

export function listToLines(list: readonly string[] | undefined): string {
    return (list ?? []).join('\n')
}

/**
 * Programs that can start other programs, or a shell, from inside: allowing one
 * allows more than it names.
 */
const RUNS_OTHERS = new Set(
    'ash awk bash busybox csh dash docker ed env expect find flock ftp gdb git ionice kubectl ksh less lua make man more nano nice node nohup perl php python python2 python3 rsync ruby script sh sed setsid ssh stdbuf strace systemd-run tar taskset tclsh tee time timeout vi vim watch xargs zip zsh'.split(
        ' ',
    ),
)

/** The programs among `entries` (commands or patterns) that can run others. */
export function escapingPrograms(entries: readonly string[]): string[] {
    const found = entries
        .map(entry => entry.split(' ')[0] ?? '')
        .map(program => program.slice(program.lastIndexOf('/') + 1))
        .filter(program => RUNS_OTHERS.has(program))
    return [...new Set(found)]
}

/** What rules would refuse on a target without a POSIX shell, and the way out. */
export interface PosixShellNeed {
    refused: string
    /** What to change in the policy instead of marking the target. */
    otherwise: string
}

/**
 * What these rules would refuse on an SSH target that is not marked as having a
 * POSIX shell; nothing if they work there as written. Follows
 * `SshControlRules::decide` on the server.
 */
export function posixShellNeed(
    rules: SshControlRules,
): PosixShellNeed | undefined {
    const exec = rules.exec
    const commands = exec.mode !== SshExecMode.None
    const scp = !!exec.scpDownload || !!exec.scpUpload
    const filesOpen =
        !!rules.sftp &&
        !rules.sftpReadOnly &&
        !rules.sftpPaths?.length &&
        !rules.sftpDeniedPaths?.length
    // Unless file transfer is unrestricted, nothing that runs is let through.
    if (!filesOpen) {
        return rules.shell || commands || scp
            ? {
                  refused: 'every shell and command',
                  otherwise: 'allow file transfer without limits',
              }
            : undefined
    }
    if (commands && exec.deniedPrograms?.length) {
        return {
            refused: 'every command run on its own',
            otherwise: 'remove the denied programs',
        }
    }
    if (
        exec.mode === SshExecMode.List &&
        (exec.patterns?.length || exec.pipes || exec.sequences || exec.sudo)
    ) {
        return {
            refused: 'commands that are not listed word for word',
            otherwise: 'list each command in full',
        }
    }
    if (exec.mode !== SshExecMode.Any && scp) {
        return { refused: 'legacy scp', otherwise: 'switch legacy scp off' }
    }
    if (rules.console && rules.consoleDirectories?.length) {
        return {
            refused: 'cd in the restricted shell',
            otherwise: 'remove the directories cd may move into',
        }
    }
    return undefined
}

/** The SSH targets in a policy's scope that are not marked as POSIX. */
export function targetsWithoutPosixShell(
    scope: { targetId?: string; targetGroupId?: string },
    targets: readonly Target[],
): Target[] {
    return targets.filter(
        target =>
            target.options.kind === 'Ssh' &&
            !target.options.posixShell &&
            (!scope.targetId || target.id === scope.targetId) &&
            (!scope.targetGroupId || target.groupId === scope.targetGroupId),
    )
}

/** A few target names, and how many more there are. */
export function targetNames(targets: readonly Target[]): string {
    const names = targets.map(target => target.name).sort()
    const more = names.length - 3
    return more > 0
        ? `${names.slice(0, 3).join(', ')} and ${more} more`
        : names.join(', ')
}

/** Who and what a policy covers, one phrase per condition. */
export function policyScope(policy: ControlPolicy): string[] {
    const parts: string[] = []
    if (policy.userId) {
        parts.push(`User ${policy.userName || 'deleted user'}`)
    }
    if (policy.roleId) {
        parts.push(`Group ${policy.roleName || 'deleted group'}`)
    }
    if (policy.targetId) {
        parts.push(`Target ${policy.targetName || 'deleted target'}`)
    }
    if (policy.targetAccountId) {
        parts.push(`Account ${policy.account || 'deleted account'}`)
    }
    if (policy.targetGroupId) {
        parts.push(`Target group ${policy.targetGroupName || 'deleted group'}`)
    }
    return parts
}

export function modeLabel(mode: ControlPolicyMode): string {
    return mode === ControlPolicyMode.Monitor ? 'Monitor only' : 'Enforced'
}

/** Whether a policy can apply to a connection to this target, by any user. */
export function appliesToTarget(
    policy: ControlPolicy,
    target: { id: string; groupId?: string; database: boolean },
): boolean {
    const kind = target.database
        ? ControlPolicyKind.Database
        : ControlPolicyKind.Ssh
    if (policy.kind !== kind) {
        return false
    }
    if (policy.targetId && policy.targetId !== target.id) {
        return false
    }
    return !policy.targetGroupId || policy.targetGroupId === target.groupId
}

/** Whether a policy can apply to a connection by this user, to any target. */
export function appliesToUser(
    policy: ControlPolicy,
    userId: string,
    roleIds: readonly string[],
): boolean {
    if (policy.userId && policy.userId !== userId) {
        return false
    }
    return !policy.roleId || roleIds.includes(policy.roleId)
}
