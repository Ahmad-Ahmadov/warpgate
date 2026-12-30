<script lang="ts">
    /**
     * Access Control → Command control: what a connection may do once it is
     * open, for a user, an access group, a target, an account or a target
     * group. Like access policies, these only ever restrict.
     *
     * When several cover one connection a request has to be allowed by every
     * one of them. A policy that only monitors refuses nothing and records
     * what it would have refused. Open sessions keep what they connected with,
     * so saving a policy offers to end the ones it covers.
     */
    import {
        api,
        type ControlPolicy,
        ControlPolicyKind,
        ControlPolicyMode,
        type ControlPolicySessions,
        type DatabaseControlRules,
        type Role,
        type SshControlRules,
        type Target,
        type TargetAccount,
        type TargetGroup,
        type User,
    } from 'admin/lib/api'
    import { stringifyError } from 'common/errors'
    import { downloadBlob } from 'common/helpers'
    import { TargetKind } from 'gateway/lib/api'
    import Badge from 'ui/Badge.svelte'
    import Button from 'ui/Button.svelte'
    import Callout from 'ui/Callout.svelte'
    import Combobox, { type ComboboxOption } from 'ui/Combobox.svelte'
    import ConfirmDialog from 'ui/ConfirmDialog.svelte'
    import EmptyState from 'ui/EmptyState.svelte'
    import Input from 'ui/Input.svelte'
    import Modal from 'ui/Modal.svelte'
    import Select from 'ui/Select.svelte'
    import SkeletonRow from 'ui/SkeletonRow.svelte'
    import Textarea from 'ui/Textarea.svelte'
    import Toggle from 'ui/Toggle.svelte'
    import { toast } from 'ui/toasts.svelte'
    import { adminPermissions } from '../../lib/store'
    import {
        cloneDatabaseRules,
        cloneSshRules,
        defaultDatabaseRules,
        defaultSshRules,
        modeLabel,
        POLICY_TEMPLATES,
        policyScope,
        posixShellNeed,
        targetNames,
        targetsWithoutPosixShell,
    } from './commandControl'
    import ControlReport from './ControlReport.svelte'
    import ControlTester from './ControlTester.svelte'
    import DatabaseRulesEditor from './DatabaseRulesEditor.svelte'
    import SshRulesEditor from './SshRulesEditor.svelte'

    let policies = $state<ControlPolicy[]>([])
    let users = $state<User[]>([])
    let targets = $state<Target[]>([])
    let roles = $state<Role[]>([])
    let targetGroups = $state<TargetGroup[]>([])
    let loading = $state(true)
    let error = $state<string | null>(null)
    let search = $state('')
    let testerOpen = $state(false)
    let reportOpen = $state(false)
    /** The template the new policy's rules started from. */
    let template = $state('')

    const shown = $derived.by(() => {
        const needle = search.trim().toLowerCase()
        return policies.filter(
            policy =>
                !needle ||
                [policy.name, policy.description, ...policyScope(policy)]
                    .join(' ')
                    .toLowerCase()
                    .includes(needle),
        )
    })

    async function load() {
        loading = true
        error = null
        try {
            ;[policies, users, targets, roles, targetGroups] =
                await Promise.all([
                    api.listControlPolicies(),
                    api.getUsers(),
                    api.getTargets(),
                    api.getRoles(),
                    api.listTargetGroups(),
                ])
        } catch (e) {
            error = await stringifyError(e)
        } finally {
            loading = false
        }
    }

    // ---- the editor ----
    let editorOpen = $state(false)
    let editing = $state<ControlPolicy | null>(null)
    /** Bumped on each opening, so the rule fields start from the rules opened. */
    let editorVersion = $state(0)
    let name = $state('')
    let description = $state('')
    let enabled = $state(true)
    let mode = $state<ControlPolicyMode>(ControlPolicyMode.Enforce)
    let userId = $state('')
    let roleId = $state('')
    let targetId = $state('')
    let accountId = $state('')
    let targetGroupId = $state('')
    let ssh = $state<SshControlRules>(defaultSshRules())
    let kind = $state<ControlPolicyKind>(ControlPolicyKind.Ssh)
    let database = $state<DatabaseControlRules>(defaultDatabaseRules())
    let accounts = $state<TargetAccount[]>([])
    let saving = $state(false)
    let saveError = $state<string | null>(null)

    const userOptions = $derived<ComboboxOption[]>(
        [...users]
            .sort((a, b) => a.username.localeCompare(b.username))
            .map(user => ({
                value: user.id,
                label: user.username,
                description: user.description || undefined,
                tag: user.ldapServerId ? 'Directory' : undefined,
            })),
    )
    const roleOptions = $derived<ComboboxOption[]>(
        [...roles]
            .sort((a, b) => a.name.localeCompare(b.name))
            .map(role => ({ value: role.id, label: role.name })),
    )
    const isDatabase = $derived(kind === ControlPolicyKind.Database)
    // A policy covers targets of its kind only.
    const targetOptions = $derived<ComboboxOption[]>(
        targets
            .filter(target =>
                isDatabase
                    ? target.options.kind === TargetKind.Postgres ||
                      target.options.kind === TargetKind.MySql
                    : target.options.kind === TargetKind.Ssh,
            )
            .sort((a, b) => a.name.localeCompare(b.name))
            .map(target => ({ value: target.id, label: target.name })),
    )
    const targetGroupOptions = $derived<ComboboxOption[]>(
        [...targetGroups]
            .sort((a, b) => a.name.localeCompare(b.name))
            .map(group => ({ value: group.id, label: group.name })),
    )
    const accountOptions = $derived<ComboboxOption[]>(
        accounts.map(account => ({
            value: account.id,
            label: account.displayName,
        })),
    )

    // The accounts of the chosen target, for narrowing a policy to one of them.
    $effect(() => {
        const target = targetId
        accounts = []
        if (!editorOpen || !target) {
            return
        }
        let cancelled = false
        api.listTargetAccounts({ id: target })
            .then(loaded => {
                if (!cancelled) {
                    accounts = loaded
                }
            })
            .catch(() => {})
        return () => {
            cancelled = true
        }
    })

    function open(policy: ControlPolicy | null) {
        editing = policy
        name = policy?.name ?? ''
        description = policy?.description ?? ''
        enabled = policy?.enabled ?? true
        mode = policy?.mode ?? ControlPolicyMode.Enforce
        userId = policy?.userId ?? ''
        roleId = policy?.roleId ?? ''
        targetId = policy?.targetId ?? ''
        accountId = policy?.targetAccountId ?? ''
        targetGroupId = policy?.targetGroupId ?? ''
        ssh = policy?.ssh ? cloneSshRules(policy.ssh) : defaultSshRules()
        kind = policy?.kind ?? ControlPolicyKind.Ssh
        database = policy?.database
            ? cloneDatabaseRules(policy.database)
            : defaultDatabaseRules()
        template = ''
        editorVersion += 1
        saveError = null
        editorOpen = true
    }

    /** Start the rules over from a template; what the policy covers stays. */
    function applyTemplate(id: string) {
        const chosen = POLICY_TEMPLATES.find(item => item.id === id)
        const nextKind = chosen?.kind ?? kind
        if (nextKind !== kind) {
            targetId = ''
            accountId = ''
        }
        kind = nextKind
        ssh = chosen?.ssh?.() ?? defaultSshRules()
        database = chosen?.database?.() ?? defaultDatabaseRules()
        editorVersion += 1
    }

    const scopeProblem = $derived(
        !userId && !roleId && !targetId && !targetGroupId
            ? 'Choose who or what it covers: a user, an access group, a target or a target group.'
            : undefined,
    )
    const rulesProblem = $derived(
        !isDatabase &&
            ssh.exec.mode === 'list' &&
            !ssh.exec.commands?.length &&
            !ssh.exec.patterns?.length
            ? 'List at least one command or pattern, or set commands to “None”.'
            : undefined,
    )
    const canSave = $derived(
        !!name.trim() && !scopeProblem && !rulesProblem && !saving,
    )

    /**
     * Targets the rules would shut out for want of a POSIX shell. Saving is not
     * held back: the target can be marked afterwards.
     */
    function lockout(
        rules: SshControlRules,
        scope: { targetId?: string; targetGroupId?: string },
    ) {
        const need = posixShellNeed(rules)
        if (!need) {
            return undefined
        }
        const affected = targetsWithoutPosixShell(scope, targets)
        return affected.length
            ? {
                  ...need,
                  names: targetNames(affected),
                  only: affected.length === 1 ? affected[0] : undefined,
              }
            : undefined
    }
    const editorLockout = $derived(
        isDatabase || scopeProblem
            ? undefined
            : lockout(ssh, { targetId, targetGroupId }),
    )

    async function save() {
        saving = true
        saveError = null
        const body = {
            name: name.trim(),
            description,
            enabled,
            mode,
            userId: userId || undefined,
            roleId: roleId || undefined,
            targetId: targetId || undefined,
            targetAccountId: targetId ? accountId || undefined : undefined,
            targetGroupId: targetGroupId || undefined,
            kind,
            ssh: isDatabase ? undefined : cloneSshRules(ssh),
            database: isDatabase ? cloneDatabaseRules(database) : undefined,
        }
        try {
            let saved: ControlPolicy
            if (editing) {
                saved = await api.updateControlPolicy({
                    id: editing.id,
                    controlPolicyDataRequest: body,
                })
                toast.success('Policy updated')
            } else {
                saved = await api.createControlPolicy({
                    controlPolicyDataRequest: body,
                })
                toast.success('Policy created')
            }
            editorOpen = false
            await load()
            await offerToEndSessions(saved, false)
        } catch (e) {
            saveError = await stringifyError(e)
        } finally {
            saving = false
        }
    }

    // ---- open sessions ----
    let ending = $state<{
        policy: ControlPolicy
        covered: ControlPolicySessions
    } | null>(null)

    /** Ask about the open sessions a change has not reached. */
    async function offerToEndSessions(policy: ControlPolicy, asked: boolean) {
        if (!$adminPermissions.sessionsTerminate) {
            return
        }
        try {
            const covered = await api.endControlPolicySessions({
                id: policy.id,
                dryRun: true,
            })
            if (covered.sessions) {
                ending = { policy, covered }
            } else if (asked) {
                toast.success('No open sessions are covered by this policy')
            }
        } catch (e) {
            error = await stringifyError(e)
        }
    }

    async function endSessions() {
        const chosen = ending
        ending = null
        if (!chosen) {
            return
        }
        try {
            const ended = await api.endControlPolicySessions({
                id: chosen.policy.id,
            })
            toast.success(
                ended.sessions === 1
                    ? 'Session ended'
                    : `${ended.sessions} sessions ended`,
            )
        } catch (e) {
            error = await stringifyError(e)
        }
    }

    // ---- delete ----
    let deleting = $state<ControlPolicy | null>(null)

    async function remove() {
        const policy = deleting
        deleting = null
        if (!policy) {
            return
        }
        try {
            await api.deleteControlPolicy({ id: policy.id })
            toast.success('Policy deleted')
            await load()
        } catch (e) {
            error = await stringifyError(e)
        }
    }

    load()
</script>

<div class="toolbar">
    <Input
        label="Search"
        labelHidden
        type="search"
        placeholder="Search policies, users, groups, targets"
        class="search"
        bind:value={search}
    />
    <div class="toolbar-end">
        <Button
            variant="ghost"
            size="compact"
            onclick={() => (reportOpen = true)}
        >
            Refusals
        </Button>
        <Button
            variant="ghost"
            size="compact"
            disabled={loading || !policies.length}
            onclick={() =>
                downloadBlob(
                    JSON.stringify(policies, null, 2),
                    'warpgate-command-control.json',
                )}
        >
            Export
        </Button>
        <Button
            variant="ghost"
            size="compact"
            disabled={!$adminPermissions.accessRolesAssign || loading}
            onclick={() => (testerOpen = true)}
        >
            Test a request
        </Button>
        <Button
            variant="primary"
            size="compact"
            icon="plus"
            disabled={!$adminPermissions.accessRolesAssign}
            onclick={() => open(null)}
        >
            New policy
        </Button>
    </div>
</div>

<Callout title="How command control works">
    A policy limits what an SSH or database connection may do; it never grants
    access. When several cover one connection, a request has to be allowed by
    <strong>every</strong>
    one of them. Anything a policy does not allow is refused. Changes apply to
    new connections.
</Callout>

{#if error}
    <Callout tone="danger" title="Something went wrong">{error}</Callout>
{/if}

{#if loading}
    <SkeletonRow rows={4} columns={[2, 2, 3, 1, 1]} />
{:else if !shown.length}
    <EmptyState
        icon="access"
        title={policies.length ? 'Nothing matches' : 'No command control yet'}
        hint="Without a policy, a connection may do whatever the account on the target can. Add one to limit shells, commands, file transfer, forwarding or database queries."
    >
        {#snippet action()}
            {#if !policies.length}
                <Button
                    variant="primary"
                    size="compact"
                    icon="plus"
                    disabled={!$adminPermissions.accessRolesAssign}
                    onclick={() => open(null)}
                >
                    New policy
                </Button>
            {/if}
        {/snippet}
    </EmptyState>
{:else}
    <div class="table-wrap">
        <table>
            <thead>
                <tr>
                    <th scope="col">Policy</th>
                    <th scope="col">Covers</th>
                    <th scope="col">Allows</th>
                    <th scope="col">Status</th>
                    <th scope="col">
                        <span class="visually-hidden">Actions</span>
                    </th>
                </tr>
            </thead>
            <tbody>
                {#each shown as policy (policy.id)}
                    <tr>
                        <td>
                            <strong>{policy.name}</strong>
                            {#if policy.description}
                                <div class="muted">{policy.description}</div>
                            {/if}
                        </td>
                        <td>
                            <ul class="covers">
                                {#each policyScope(policy) as part (part)}
                                    <li>{part}</li>
                                {/each}
                            </ul>
                        </td>
                        <td class="rules">
                            {policy.summary}
                            {#if policy.enabled && policy.ssh}
                                {@const shut = lockout(policy.ssh, policy)}
                                {#if shut}
                                    <p class="problem">
                                        {policy.mode ===
                                        ControlPolicyMode.Monitor
                                            ? 'Would refuse'
                                            : 'Refuses'}
                                        {shut.refused} on {shut.names}: no POSIX
                                        shell is marked there.
                                    </p>
                                {/if}
                            {/if}
                        </td>
                        <td>
                            {#if !policy.enabled}
                                <Badge>Off</Badge>
                            {:else}
                                <Badge
                                    tone={policy.mode ===
                                    ControlPolicyMode.Monitor
                                        ? 'warning'
                                        : 'success'}
                                >
                                    {modeLabel(policy.mode)}
                                </Badge>
                            {/if}
                        </td>
                        <td>
                            <div class="row-actions">
                                <Button
                                    variant="ghost"
                                    size="compact"
                                    icon="edit"
                                    disabled={!$adminPermissions.accessRolesAssign}
                                    onclick={() => open(policy)}
                                >
                                    Edit
                                </Button>
                                {#if $adminPermissions.sessionsTerminate}
                                    <Button
                                        variant="ghost"
                                        size="compact"
                                        onclick={() =>
                                            offerToEndSessions(policy, true)}
                                    >
                                        End sessions
                                    </Button>
                                {/if}
                                <Button
                                    variant="quiet-destructive"
                                    size="compact"
                                    icon="trash"
                                    disabled={!$adminPermissions.accessRolesAssign}
                                    onclick={() => (deleting = policy)}
                                >
                                    Delete
                                </Button>
                            </div>
                        </td>
                    </tr>
                {/each}
            </tbody>
        </table>
    </div>
{/if}

<ControlTester bind:open={testerOpen} {users} {targets} />
<ControlReport bind:open={reportOpen} />

<Modal
    bind:open={editorOpen}
    title={editing
        ? 'Edit command control policy'
        : 'New command control policy'}
    size="lg"
>
    <form
        id="control-policy-form"
        class="form"
        onsubmit={event => {
            event.preventDefault()
            if (canSave) {
                save()
            }
        }}
    >
        <section class="section">
            <h3>Policy</h3>
            {#if !editing}
                <Select
                    label="Start from"
                    options={[
                        { value: '', label: 'A blank policy' },
                        ...POLICY_TEMPLATES.map(item => ({
                            value: item.id,
                            label: item.label,
                        })),
                    ]}
                    bind:value={template}
                    onchange={event =>
                        applyTemplate(
                            (event.target as HTMLSelectElement).value,
                        )}
                />
            {/if}
            <div class="pair">
                <Input
                    label="Name"
                    required
                    bind:value={name}
                    placeholder="Read-only operators"
                />
                <Select
                    label="When something is not allowed"
                    options={[
                        {
                            value: ControlPolicyMode.Enforce,
                            label: 'Refuse it',
                        },
                        {
                            value: ControlPolicyMode.Monitor,
                            label: 'Let it through and record it',
                        },
                    ]}
                    bind:value={mode}
                />
            </div>
            <Textarea
                label="Description"
                rows={2}
                mono={false}
                resize="vertical"
                bind:value={description}
            />
            <Toggle
                label="Policy is on"
                checked={enabled}
                onchange={value => (enabled = value)}
                hint="An off policy is kept but ignored."
            />
            {#if mode === ControlPolicyMode.Monitor}
                <p class="hint">
                    Nothing is refused. The audit log records what enforcing
                    this policy would have refused.
                </p>
            {/if}
        </section>

        <section class="section">
            <h3>Covers</h3>
            <Select
                label="Connections to"
                options={[
                    { value: ControlPolicyKind.Ssh, label: 'SSH servers' },
                    {
                        value: ControlPolicyKind.Database,
                        label: 'PostgreSQL and MySQL databases',
                    },
                ]}
                bind:value={kind}
                disabled={!!editing}
                onchange={() => {
                    targetId = ''
                    accountId = ''
                }}
            />
            <p class="hint">
                The policy applies when every item you choose matches the
                connection. Choose at least one.
            </p>
            <div class="pair">
                <Combobox
                    label="User"
                    options={userOptions}
                    bind:value={userId}
                    placeholder="Anyone"
                />
                <Combobox
                    label="Access group"
                    options={roleOptions}
                    bind:value={roleId}
                    placeholder="Any group"
                />
                <Combobox
                    label="Target"
                    options={targetOptions}
                    bind:value={targetId}
                    placeholder="Any target"
                    onchange={() => (accountId = '')}
                />
                {#if targetId}
                    <Combobox
                        label="Account"
                        options={accountOptions}
                        bind:value={accountId}
                        placeholder="Any account on the target"
                    />
                {/if}
                <Combobox
                    label="Target group"
                    options={targetGroupOptions}
                    bind:value={targetGroupId}
                    placeholder="Any target group"
                />
            </div>
            {#if scopeProblem && name.trim()}
                <p class="problem" role="alert">{scopeProblem}</p>
            {/if}
        </section>

        <section class="section">
            <h3>Allows</h3>
            {#key editorVersion}
                {#if isDatabase}
                    <DatabaseRulesEditor bind:rules={database} />
                {:else}
                    <SshRulesEditor bind:rules={ssh} />
                {/if}
            {/key}
            {#if rulesProblem}
                <p class="problem" role="alert">{rulesProblem}</p>
            {/if}
            {#if editorLockout}
                <Callout
                    tone="danger"
                    assertive={false}
                    title="This would refuse {editorLockout.refused} on {editorLockout.names}"
                >
                    {editorLockout.only ? 'The target is' : 'These targets are'}
                    not marked as having a POSIX shell. If the account there runs
                    sh, bash or zsh, switch on “POSIX shell” in
                    {#if editorLockout.only}
                        <a href="#/config/targets/{editorLockout.only.id}"
                            >the target’s options</a
                        >.
                    {:else}
                        each target’s options.
                    {/if}
                    Otherwise {editorLockout.otherwise}.
                </Callout>
            {/if}
        </section>

        {#if saveError}
            <Callout tone="danger" title="Could not save">{saveError}</Callout>
        {/if}
    </form>

    {#snippet footer()}
        <Button variant="ghost" onclick={() => (editorOpen = false)}
            >Cancel</Button
        >
        <Button
            variant="primary"
            type="submit"
            form="control-policy-form"
            disabled={!canSave}
        >
            {saving ? 'Saving…' : editing ? 'Save changes' : 'Create policy'}
        </Button>
    {/snippet}
</Modal>

<ConfirmDialog
    open={!!ending}
    title="End the open sessions this policy covers?"
    confirmLabel="End sessions"
    onconfirm={endSessions}
    oncancel={() => (ending = null)}
>
    {#if ending}
        {ending.covered.sessions}
        {ending.covered.sessions === 1 ? 'open session' : 'open sessions'}
        of
        {ending.covered.users.join(', ')}
        connected before “{ending.policy.name}” was as it is now, and
        {ending.covered.sessions === 1 ? 'keeps' : 'keep'}
        the old limits until reconnecting. Ending interrupts whatever is
        running.
    {/if}
</ConfirmDialog>

<ConfirmDialog
    open={!!deleting}
    title="Delete the policy {deleting?.name}?"
    confirmLabel="Delete"
    onconfirm={remove}
    oncancel={() => (deleting = null)}
>
    {#if deleting}
        New connections it covered will no longer be limited by it. Sessions
        that are open keep its limits until they reconnect.
    {/if}
</ConfirmDialog>

<style>
    .toolbar {
        display: flex;
        flex-wrap: wrap;
        align-items: center;
        gap: var(--wg-space-md);
        margin: var(--wg-space-lg) 0 var(--wg-space-md);
    }

    .toolbar :global(.search) {
        min-width: 14rem;
        flex: 1 1 14rem;
    }

    .toolbar-end {
        display: flex;
        gap: var(--wg-space-sm);
        margin-left: auto;
    }

    .table-wrap {
        position: relative;
        margin-top: var(--wg-space-md);
        overflow-x: auto;
        border: var(--wg-border-width) solid var(--wg-border);
        border-radius: var(--wg-radius-panel);
        background: var(--wg-sheet-bg);
    }

    table {
        width: 100%;
        border-collapse: collapse;
        font: var(--wg-text-body-md);
    }

    th {
        padding: var(--wg-space-xs) var(--wg-space-md);
        text-align: left;
        color: var(--wg-text-muted);
        font: var(--wg-text-label-md);
        border-bottom: var(--wg-border-width) solid var(--wg-border);
        white-space: nowrap;
    }

    td {
        padding: var(--wg-space-sm) var(--wg-space-md);
        border-bottom: var(--wg-border-width) solid var(--wg-border);
        vertical-align: top;
    }

    tbody tr {
        transition: background var(--wg-duration-fast) var(--wg-easing);
    }

    tbody tr:hover {
        background: var(--wg-row-hover);
    }

    .rules {
        max-width: 28rem;
        color: var(--wg-text-muted);
    }

    .muted {
        color: var(--wg-text-muted);
        font: var(--wg-text-label-md);
    }

    .covers {
        margin: 0;
        padding: 0;
        list-style: none;
    }

    .row-actions {
        display: flex;
        gap: var(--wg-space-xs);
        justify-content: flex-end;
    }

    .visually-hidden {
        position: absolute;
        width: 1px;
        height: 1px;
        overflow: hidden;
        clip-path: inset(50%);
        white-space: nowrap;
    }

    .form {
        display: flex;
        flex-direction: column;
        gap: var(--wg-space-lg);
    }

    .section {
        display: flex;
        flex-direction: column;
        gap: var(--wg-space-md);
        padding-bottom: var(--wg-space-lg);
        border-bottom: var(--wg-border-width) solid var(--wg-border);
    }

    .section:last-of-type {
        border-bottom: 0;
        padding-bottom: 0;
    }

    h3 {
        margin: 0;
        font: var(--wg-text-label-md);
    }

    .pair {
        display: grid;
        grid-template-columns: 1fr 1fr;
        gap: var(--wg-space-md);
    }

    @media (max-width: 640px) {
        .pair {
            grid-template-columns: 1fr;
        }
    }

    .hint {
        margin: 0;
        font: var(--wg-text-label-md);
        color: var(--wg-text-subtle);
    }

    .problem {
        margin: 0;
        font: var(--wg-text-label-md);
        color: var(--wg-error);
    }
</style>
