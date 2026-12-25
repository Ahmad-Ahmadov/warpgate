<script lang="ts">
    /**
     * The command control policies that can limit connections to one target, or
     * by one user. Shown on their pages; edited under Access control.
     */
    import { api, type ControlPolicy, ControlPolicyMode } from 'admin/lib/api'
    import { stringifyError } from 'common/errors'
    import Badge from 'ui/Badge.svelte'
    import Callout from 'ui/Callout.svelte'
    import {
        appliesToTarget,
        appliesToUser,
        modeLabel,
        policyScope,
        posixShellNeed,
    } from './commandControl'

    interface Props {
        /** The target shown: policies for its users are listed. */
        target?: {
            id: string
            groupId?: string
            database: boolean
            /** An SSH target's “POSIX shell” switch. */
            posixShell?: boolean
        }
        /** The user shown, with the access groups they are in. */
        user?: { id: string; roleIds: string[] }
    }

    let { target, user }: Props = $props()

    let policies = $state<ControlPolicy[] | null>(null)
    let error = $state<string | null>(null)

    api.listControlPolicies()
        .then(loaded => {
            policies = loaded
        })
        .catch(async e => {
            error = await stringifyError(e)
        })

    const applying = $derived(
        (policies ?? []).filter(
            policy =>
                policy.enabled &&
                (target
                    ? appliesToTarget(policy, target)
                    : !!user && appliesToUser(policy, user.id, user.roleIds)),
        ),
    )
</script>

{#if error}
    <Callout tone="danger" title="Could not load command control"
        >{error}</Callout
    >
{:else if policies}
    {#if applying.length}
        <p class="hint">
            {target
                ? 'These can limit what a connection to this target may do, depending on who connects.'
                : 'These can limit what this user’s connections may do, depending on the target.'}
            Where several cover one connection, all of them apply.
        </p>
        <ul>
            {#each applying as policy (policy.id)}
                <li>
                    <div class="title">
                        <strong>{policy.name}</strong>
                        <Badge
                            tone={policy.mode === ControlPolicyMode.Monitor
                                ? 'warning'
                                : 'success'}
                        >
                            {modeLabel(policy.mode)}
                        </Badge>
                        <span class="hint"
                            >{policyScope(policy).join(', ')}</span
                        >
                    </div>
                    <p class="summary">{policy.summary}</p>
                    {#if target && !target.posixShell && policy.ssh}
                        {@const need = posixShellNeed(policy.ssh)}
                        {#if need}
                            <p class="problem">
                                {policy.mode === ControlPolicyMode.Monitor
                                    ? 'Would refuse'
                                    : 'Refuses'}
                                {need.refused} here, because this target is not
                                marked as having a POSIX shell.
                            </p>
                        {/if}
                    {/if}
                </li>
            {/each}
        </ul>
    {:else}
        <p class="hint">
            No command control policy applies
            {target ? 'to this target' : 'to this user'}.
        </p>
    {/if}
    <p class="hint">
        <a href="#/config/access-control/commands">Manage command control</a>
    </p>
{/if}

<style>
    ul {
        margin: 0 0 var(--wg-space-md);
        padding: 0;
        list-style: none;
    }

    li {
        padding: var(--wg-space-sm) 0;
        border-bottom: var(--wg-border-width) solid var(--wg-border);
        font: var(--wg-text-body-md);
    }

    .title {
        display: flex;
        flex-wrap: wrap;
        align-items: center;
        gap: var(--wg-space-sm);
    }

    .summary {
        margin: var(--wg-space-xs) 0 0;
        color: var(--wg-text-muted);
    }

    .problem {
        margin: var(--wg-space-xs) 0 0;
        font: var(--wg-text-label-md);
        color: var(--wg-error);
    }

    .hint {
        margin: 0 0 var(--wg-space-sm);
        font: var(--wg-text-label-md);
        color: var(--wg-text-subtle);
    }

    .title .hint {
        margin: 0;
    }

    a {
        color: var(--wg-secondary);
    }
</style>
