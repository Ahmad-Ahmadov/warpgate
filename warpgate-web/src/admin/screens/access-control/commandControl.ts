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
        exec: { mode: SshExecMode.None, commands: [], denied: [] },
        sftp: false,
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
        },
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
