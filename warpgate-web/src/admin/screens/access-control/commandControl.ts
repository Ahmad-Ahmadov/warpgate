import {
    type ControlPolicy,
    ControlPolicyMode,
    type SshControlRules,
    SshExecMode,
} from 'admin/lib/api'

/** What a new SSH policy starts from: signing in works, and nothing else. */
export function defaultSshRules(): SshControlRules {
    return {
        version: 1,
        shell: false,
        console: false,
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
        sftpPaths: [...(rules.sftpPaths ?? [])],
        sftpDeniedPaths: [...(rules.sftpDeniedPaths ?? [])],
        forwarding: { ...defaults.forwarding, ...rules.forwarding },
        env: [...(rules.env ?? [])],
    }
}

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
    target: { id: string; groupId?: string },
): boolean {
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
