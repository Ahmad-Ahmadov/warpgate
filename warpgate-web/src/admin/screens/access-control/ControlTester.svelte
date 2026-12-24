<script lang="ts">
    /**
     * Ask the server what one request on one connection would get from the
     * policies as they are saved. Nothing is connected to, run or recorded.
     */
    import {
        api,
        type ControlEvaluation,
        SshRequestKind,
        type Target,
        type TargetAccount,
        type User,
    } from 'admin/lib/api'
    import { stringifyError } from 'common/errors'
    import { TargetKind } from 'gateway/lib/api'
    import Badge from 'ui/Badge.svelte'
    import Button from 'ui/Button.svelte'
    import Callout from 'ui/Callout.svelte'
    import Combobox, { type ComboboxOption } from 'ui/Combobox.svelte'
    import Input from 'ui/Input.svelte'
    import Modal from 'ui/Modal.svelte'
    import Select from 'ui/Select.svelte'
    import Textarea from 'ui/Textarea.svelte'
    import { modeLabel } from './commandControl'

    interface Props {
        open?: boolean
        users: User[]
        targets: Target[]
    }

    let { open = $bindable(false), users, targets }: Props = $props()

    interface Kind {
        value: SshRequestKind
        label: string
        /** The label of the value this kind needs, if it needs one. */
        needs?: string
        placeholder?: string
    }

    const KINDS: Kind[] = [
        {
            value: SshRequestKind.Exec,
            label: 'Run a command',
            needs: 'Command',
            placeholder: 'systemctl status nginx',
        },
        { value: SshRequestKind.Shell, label: 'Open a shell' },
        {
            value: SshRequestKind.Subsystem,
            label: 'Start a subsystem',
            needs: 'Subsystem',
            placeholder: 'sftp',
        },
        {
            value: SshRequestKind.Env,
            label: 'Set an environment variable',
            needs: 'Variable name',
            placeholder: 'LANG',
        },
        { value: SshRequestKind.LocalForward, label: 'Forward a local port' },
        { value: SshRequestKind.RemoteForward, label: 'Forward a remote port' },
        {
            value: SshRequestKind.LocalSocketForward,
            label: 'Connect to a Unix socket',
        },
        {
            value: SshRequestKind.RemoteSocketForward,
            label: 'Listen on a Unix socket',
        },
        { value: SshRequestKind.AgentForward, label: 'Forward the SSH agent' },
        { value: SshRequestKind.X11, label: 'Forward X11' },
        {
            value: SshRequestKind.SftpRead,
            label: 'Read a path over SFTP',
            needs: 'Path',
            placeholder: '/srv/app/config.yml',
        },
        {
            value: SshRequestKind.SftpWrite,
            label: 'Change a path over SFTP',
            needs: 'Path',
            placeholder: '/srv/app/config.yml',
        },
    ]

    let userId = $state('')
    let targetId = $state('')
    let accountId = $state('')
    let request = $state<SshRequestKind>(SshRequestKind.Exec)
    let value = $state('')
    /** Asking about a database query, not an SSH request. */
    let databases = $state<'ssh' | 'database'>('ssh')
    let sql = $state('')
    let accounts = $state<TargetAccount[]>([])
    let result = $state<ControlEvaluation | null>(null)
    let failure = $state<string | null>(null)
    let testing = $state(false)

    const kind = $derived(KINDS.find(item => item.value === request))
    const userOptions = $derived<ComboboxOption[]>(
        [...users]
            .sort((a, b) => a.username.localeCompare(b.username))
            .map(user => ({ value: user.id, label: user.username })),
    )
    const targetOptions = $derived<ComboboxOption[]>(
        targets
            .filter(target =>
                databases === 'database'
                    ? target.options.kind === TargetKind.Postgres ||
                      target.options.kind === TargetKind.MySql
                    : target.options.kind === TargetKind.Ssh,
            )
            .sort((a, b) => a.name.localeCompare(b.name))
            .map(target => ({ value: target.id, label: target.name })),
    )
    const accountOptions = $derived<ComboboxOption[]>(
        accounts.map(account => ({
            value: account.id,
            label: account.displayName,
        })),
    )
    const canTest = $derived(
        !!userId &&
            !!targetId &&
            (databases === 'database'
                ? !!sql.trim()
                : !kind?.needs || !!value.trim()) &&
            !testing,
    )

    $effect(() => {
        const target = targetId
        accounts = []
        accountId = ''
        if (!open || !target) {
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

    // An answer is about the question as it was asked.
    $effect(() => {
        void [userId, targetId, accountId, request, value, databases, sql]
        result = null
        failure = null
    })

    async function test() {
        testing = true
        result = null
        failure = null
        try {
            const connection = {
                userId,
                targetId,
                targetAccountId: accountId || undefined,
            }
            result =
                databases === 'database'
                    ? await api.evaluateSqlControlPolicies({
                          sqlEvaluationRequest: { ...connection, sql },
                      })
                    : await api.evaluateControlPolicies({
                          controlEvaluationRequest: {
                              ...connection,
                              request,
                              value: kind?.needs ? value : undefined,
                          },
                      })
        } catch (e) {
            failure = await stringifyError(e)
        } finally {
            testing = false
        }
    }
</script>

<Modal bind:open title="Test a request" size="lg">
    <form
        id="control-test-form"
        class="form"
        onsubmit={event => {
            event.preventDefault()
            if (canTest) {
                test()
            }
        }}
    >
        <p class="hint">
            Asks what the saved policies would answer. Nothing is connected to
            or run. It does not check whether the user has access to the target.
        </p>
        <Select
            label="Connection"
            options={[
                { value: 'ssh', label: 'SSH' },
                { value: 'database', label: 'Database' },
            ]}
            bind:value={databases}
            onchange={() => (targetId = '')}
        />
        <div class="pair">
            <Combobox
                label="User"
                options={userOptions}
                bind:value={userId}
                placeholder="Choose a user"
            />
            <Combobox
                label="Target"
                options={targetOptions}
                bind:value={targetId}
                placeholder="Choose a target"
            />
            {#if accounts.length > 1}
                <Combobox
                    label="Account"
                    options={accountOptions}
                    bind:value={accountId}
                    placeholder="Choose an account"
                />
            {/if}
            {#if databases === 'ssh'}
                <Select
                    label="Request"
                    options={KINDS.map(item => ({
                        value: item.value,
                        label: item.label,
                    }))}
                    bind:value={request}
                />
            {/if}
        </div>
        {#if databases === 'database'}
            <Textarea label="Query" rows={4} bind:value={sql} />
        {:else if kind?.needs}
            <Input
                label={kind.needs}
                mono
                bind:value
                placeholder={kind.placeholder}
            />
        {/if}
        {#if databases === 'ssh' && kind?.needs === 'Path'}
            <p class="hint">
                Give the path links lead to: on a connection they are followed
                before the path is judged.
            </p>
        {/if}

        {#if failure}
            <Callout tone="danger" title="Could not test">{failure}</Callout>
        {/if}

        {#if result}
            <div class="verdict" class:refused={!result.allowed} role="status">
                <strong>{result.allowed ? 'Allowed' : 'Refused'}</strong>
                <span>
                    {#if result.message}
                        {result.message}
                    {:else if !result.policies.length}
                        No policy covers this connection, so nothing is
                        restricted.
                    {:else}
                        Every enforced policy that covers the connection allows
                        it.
                    {/if}
                </span>
            </div>
            {#if result.policies.length}
                <ul class="policies">
                    {#each result.policies as policy (policy.id)}
                        <li>
                            <Badge tone={policy.allows ? 'success' : 'danger'}>
                                {policy.allows ? 'Allows' : 'Refuses'}
                            </Badge>
                            <span>{policy.name}</span>
                            <span class="muted">
                                {modeLabel(policy.mode)}{policy.readable
                                    ? ''
                                    : ', rules unreadable'}
                            </span>
                        </li>
                    {/each}
                </ul>
            {/if}
        {/if}
    </form>

    {#snippet footer()}
        <Button variant="ghost" onclick={() => (open = false)}>Close</Button>
        <Button
            variant="primary"
            type="submit"
            form="control-test-form"
            disabled={!canTest}
        >
            {testing ? 'Testing…' : 'Test'}
        </Button>
    {/snippet}
</Modal>

<style>
    .form {
        display: flex;
        flex-direction: column;
        gap: var(--wg-space-md);
    }

    .pair {
        display: grid;
        grid-template-columns: 1fr 1fr;
        gap: var(--wg-space-md);
    }

    .hint,
    .muted {
        margin: 0;
        font: var(--wg-text-label-md);
        color: var(--wg-text-subtle);
    }

    .verdict {
        display: flex;
        flex-wrap: wrap;
        align-items: baseline;
        gap: var(--wg-space-md);
        padding: var(--wg-space-md);
        border-left: 4px solid var(--wg-tertiary);
        border-radius: var(--wg-radius-panel);
        background: var(--wg-secondary-tint);
        font: var(--wg-text-body-md);
    }

    .verdict strong {
        font: var(--wg-text-headline-md);
    }

    .verdict.refused {
        border-left-color: var(--wg-error);
    }

    .policies {
        margin: 0;
        padding: 0;
        list-style: none;
    }

    .policies li {
        display: flex;
        flex-wrap: wrap;
        align-items: center;
        gap: var(--wg-space-sm);
        padding: var(--wg-space-xs) 0;
        font: var(--wg-text-body-md);
    }

    @media (max-width: 640px) {
        .pair {
            grid-template-columns: 1fr;
        }
    }
</style>
