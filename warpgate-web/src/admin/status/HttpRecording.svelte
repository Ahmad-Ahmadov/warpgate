<script lang="ts">
    /**
     * An HTTP session's record: what the user asked the target for, newest
     * first, and still arriving while the session runs.
     *
     * It opens on what the user did (pages, changes, failures, leaving
     * Warpgate); what their pages loaded by themselves is one choice away.
     */
    import type { Recording } from 'admin/lib/api'
    import DelayedSpinner from 'common/DelayedSpinner.svelte'
    import { stringifyError } from 'common/errors'
    import { onDestroy, onMount } from 'svelte'
    import Button from 'ui/Button.svelte'
    import Callout from 'ui/Callout.svelte'
    import Input from 'ui/Input.svelte'
    import SegmentedControl from 'ui/SegmentedControl.svelte'
    import StatusMarker from 'ui/StatusMarker.svelte'
    import {
        type ActivityLine,
        followActivity,
        formatSize,
        formatTook,
        isAction,
    } from './httpActivity'

    interface Props {
        recording: Recording
    }

    let { recording }: Props = $props()

    const PAGE_SIZE = 200

    let lines: ActivityLine[] = $state.raw([])
    let loaded = $state(false)
    let live = $state(false)
    let error: string | null = $state(null)
    let view: 'actions' | 'all' = $state('actions')
    let search: string | undefined = $state('')
    let shown = $state(PAGE_SIZE)

    // Arrivals are shown once per frame, however fast they come
    let arrived: ActivityLine[] = []
    function add(more: ActivityLine[]) {
        if (!more.length) {
            return
        }
        if (!arrived.length) {
            requestAnimationFrame(() => {
                // Lines are written as requests end; they are listed by when
                // they began
                lines = lines
                    .concat(arrived)
                    .sort((a, b) => b.time.localeCompare(a.time))
                arrived = []
            })
        }
        arrived = arrived.concat(more)
    }

    const stop = new AbortController()

    onMount(async () => {
        try {
            await followActivity(
                recording,
                {
                    add,
                    live: value => {
                        live = value
                    },
                },
                stop.signal,
            )
        } catch (e) {
            if (!stop.signal.aborted) {
                error = await stringifyError(e)
            }
        }
        loaded = true
    })

    onDestroy(() => stop.abort())

    const actions = $derived(lines.filter(isAction))
    // Listed with the requests, but not counted as ones
    const gaps = $derived(lines.filter(line => line.kind === 'gap').length)

    const matching = $derived.by(() => {
        const list = view === 'actions' ? actions : lines
        const needle = search?.trim().toLowerCase()
        if (!needle) {
            return list
        }
        // What was left out could be what is searched for: a gap stays listed
        return list.filter(
            line =>
                line.kind === 'gap' ||
                `${line.method} ${line.path} ${line.redirect ?? ''}`
                    .toLowerCase()
                    .includes(needle),
        )
    })

    function statusTone(status: number | undefined): string {
        if (status === undefined || status >= 500) {
            return 'bad'
        }
        if (status >= 400) {
            return 'warn'
        }
        return status >= 300 ? 'quiet' : 'good'
    }
</script>

{#if error}
    <Callout tone="danger" title="Could not load the recording">
        {error}
    </Callout>
{/if}

{#if !loaded && !lines.length}
    <DelayedSpinner />
{:else}
    <div class="bar">
        <SegmentedControl
            label="What to list"
            bind:value={view}
            onchange={() => (shown = PAGE_SIZE)}
            segments={[
                {
                    value: 'actions',
                    label: 'Pages and changes',
                    count: actions.length - gaps,
                },
                {
                    value: 'all',
                    label: 'All requests',
                    count: lines.length - gaps,
                },
            ]}
        />
        <Input
            class="search"
            type="search"
            label="Find a request"
            labelHidden
            placeholder="Find by path or method"
            mono
            bind:value={search}
        />
        {#if live}
            <StatusMarker kind="live" label="Updating live" />
        {/if}
    </div>

    {#if !matching.length}
        <p class="none">
            {#if !lines.length}
                No requests have been recorded yet.
            {:else if search?.trim()}
                Nothing here matches that search.
            {:else}
                Only page resources have been requested. Choose All requests to
                see them.
            {/if}
        </p>
    {:else}
        <div class="scroll">
            <table>
                <thead>
                    <tr>
                        <th>Time</th>
                        <th>Request</th>
                        <th>Status</th>
                        <th class="num">Received</th>
                        <th class="num">Took</th>
                    </tr>
                </thead>
                <tbody>
                    {#each matching.slice(0, shown) as line (line)}
                        <tr class:left={line.left}>
                            <td
                                class="time"
                                title={new Date(line.time).toLocaleString()}
                            >
                                {new Date(line.time).toLocaleTimeString()}
                            </td>
                            {#if line.kind === 'gap'}
                                <td class="missed" colspan="4">
                                    Requests not recorded around here:
                                    {line.missed}. They arrived faster than they
                                    could be written.
                                </td>
                            {:else}
                                <td class="request">
                                    <span class="method">{line.method}</span>
                                    <span class="path">{line.path}</span>
                                    {#if line.kind === 'page'}
                                        <span class="tag">page</span>
                                    {:else if line.kind === 'websocket'}
                                        <span class="tag">WebSocket</span>
                                    {/if}
                                    {#if line.redirect}
                                        <span class="detail">
                                            {line.left
                                                ? 'Left Warpgate for'
                                                : 'Redirected to'}
                                            <span class="path"
                                                >{line.redirect}</span
                                            >
                                        </span>
                                    {/if}
                                    {#if line.note}
                                        <span class="detail">{line.note}</span>
                                    {/if}
                                    {#if line.sent}
                                        <span class="detail">
                                            Sent {formatSize(line.sent)}
                                        </span>
                                    {/if}
                                </td>
                                <td class="status {statusTone(line.status)}">
                                    {#if line.status !== undefined}
                                        {line.status}
                                    {:else if line.kind !== 'websocket'}
                                        none
                                    {/if}
                                </td>
                                <td class="num">{formatSize(line.received)}</td>
                                <td class="num">
                                    {formatTook(line.duration_ms)}
                                </td>
                            {/if}
                        </tr>
                    {/each}
                </tbody>
            </table>
        </div>
        {#if shown < matching.length}
            <Button variant="ghost" onclick={() => (shown += PAGE_SIZE)}>
                Show more
            </Button>
        {/if}
    {/if}
{/if}

<style>
    .bar {
        display: flex;
        flex-wrap: wrap;
        align-items: center;
        gap: var(--wg-space-md);
        margin-bottom: var(--wg-space-md);
    }

    .bar :global(.search) {
        flex: 1 1 14rem;
        max-width: 24rem;
    }

    .none {
        color: var(--wg-text-muted);
    }

    .scroll {
        overflow-x: auto;
        border: var(--wg-border-width) solid var(--wg-border);
        border-radius: var(--wg-radius-panel);
        background: var(--wg-surface-container);
    }

    table {
        width: 100%;
        border-collapse: collapse;
        font: var(--wg-text-body-md);
    }

    th {
        padding: var(--wg-space-sm) var(--wg-space-md);
        border-bottom: var(--wg-border-width) solid var(--wg-border);
        color: var(--wg-text-muted);
        font: var(--wg-text-label-sm);
        text-align: left;
    }

    td {
        padding: var(--wg-space-sm) var(--wg-space-md);
        border-bottom: var(--wg-border-width) solid var(--wg-border);
        vertical-align: top;
    }

    tbody tr:last-child td {
        border-bottom: 0;
    }

    /* Leaving Warpgate is where the record ends: it must not be skimmed past */
    tbody tr.left td {
        background: var(--wg-tertiary-tint);
    }

    .num {
        text-align: right;
        white-space: nowrap;
        font-variant-numeric: tabular-nums;
    }

    .time {
        white-space: nowrap;
        color: var(--wg-text-muted);
        font-variant-numeric: tabular-nums;
    }

    .request {
        width: 100%;
        overflow-wrap: anywhere;
    }

    .method,
    .path {
        font: var(--wg-text-code-md);
    }

    .method {
        margin-right: var(--wg-space-sm);
        color: var(--wg-text-muted);
        font-weight: 600;
    }

    .tag {
        margin-left: var(--wg-space-sm);
        padding: 0 var(--wg-space-xs);
        border: var(--wg-border-width) solid var(--wg-border);
        border-radius: var(--wg-radius-badge);
        color: var(--wg-text-muted);
        font: var(--wg-text-label-sm);
        white-space: nowrap;
    }

    .detail {
        display: block;
        color: var(--wg-text-subtle);
        font: var(--wg-text-label-sm);
    }

    .status {
        font: var(--wg-text-code-md);
    }

    .status.good {
        color: var(--wg-tertiary);
    }

    .status.quiet {
        color: var(--wg-text-muted);
    }

    .status.warn,
    .status.bad,
    .missed {
        color: var(--wg-error);
        font-weight: 600;
    }
</style>
