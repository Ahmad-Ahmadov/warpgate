<script lang="ts">
    /**
     * What command control policies refused, or would have refused, read from
     * the audit log: by policy, then the latest events.
     */
    import { api, type LogEntry } from 'admin/lib/api'
    import { stringifyError } from 'common/errors'
    import { downloadBlob } from 'common/helpers'
    import Badge from 'ui/Badge.svelte'
    import Button from 'ui/Button.svelte'
    import Callout from 'ui/Callout.svelte'
    import Modal from 'ui/Modal.svelte'
    import Select from 'ui/Select.svelte'
    import SkeletonRow from 'ui/SkeletonRow.svelte'

    interface Props {
        open?: boolean
    }

    let { open = $bindable(false) }: Props = $props()

    const PAGE = 500
    /** Entries read at most, so that a long range stays quick. */
    const MOST = 5000
    /** Events listed on screen; the download has all that were read. */
    const LISTED = 100

    interface Refusal {
        time: Date
        user: string
        target: string
        policy: string
        request: string
        detail: string
        refused: boolean
    }

    let days = $state('7')
    let events = $state<Refusal[]>([])
    let capped = $state(false)
    let loading = $state(false)
    let error = $state<string | null>(null)
    /** An answer to an earlier choice of range is dropped. */
    let generation = 0

    function refusal(entry: LogEntry): Refusal | null {
        const values = entry.values ?? {}
        const type = String(values._type ?? '')
        if (!type.startsWith('CommandControl')) {
            return null
        }
        return {
            time: entry.timestamp,
            user: String(values.username ?? entry.username ?? ''),
            target: String(values.target_name ?? ''),
            policy: String(values.policy_name ?? 'Policies could not be read'),
            request: String(values.request ?? 'connection'),
            detail: String(values.detail ?? entry.text),
            refused: !type.startsWith('CommandControlMonitored'),
        }
    }

    async function load(range: string) {
        const current = ++generation
        const cutoff = Date.now() - Number(range) * 86_400_000
        loading = true
        error = null
        try {
            const found: Refusal[] = []
            let before: Date | undefined
            let read = 0
            while (read < MOST) {
                const logs = await api.getLogs({
                    getLogsRequest: {
                        target: 'audit',
                        search: 'CommandControl',
                        limit: PAGE,
                        before,
                    },
                })
                if (current !== generation) {
                    return
                }
                read += logs.length
                for (const entry of logs) {
                    const item = refusal(entry)
                    if (item && item.time.getTime() >= cutoff) {
                        found.push(item)
                    }
                }
                const last = logs.at(-1)
                if (
                    !last ||
                    logs.length < PAGE ||
                    last.timestamp.getTime() < cutoff
                ) {
                    break
                }
                before = last.timestamp
            }
            capped = read >= MOST
            events = found
        } catch (e) {
            error = await stringifyError(e)
        }
        if (current === generation) {
            loading = false
        }
    }

    $effect(() => {
        if (open) {
            load(days)
        }
    })

    const byPolicy = $derived.by(() => {
        const rows: Record<
            string,
            { refused: number; monitored: number; users: string[]; last: Date }
        > = Object.create(null)
        for (const event of events) {
            rows[event.policy] ??= {
                refused: 0,
                monitored: 0,
                users: [],
                last: event.time,
            }
            const row = rows[event.policy]
            if (!row) {
                continue
            }
            if (event.refused) {
                row.refused += 1
            } else {
                row.monitored += 1
            }
            if (!row.users.includes(event.user)) {
                row.users.push(event.user)
            }
            if (event.time > row.last) {
                row.last = event.time
            }
        }
        return Object.entries(rows)
            .map(([policy, row]) => ({ policy, ...row }))
            .sort((a, b) => b.refused + b.monitored - (a.refused + a.monitored))
    })

    function cell(value: string): string {
        // A spreadsheet runs a cell that starts with one of these as a formula.
        const safe = /^[=+\-@\t\r]/.test(value) ? `'${value}` : value
        return `"${safe.replaceAll('"', '""')}"`
    }

    function download() {
        const rows = [
            [
                'time',
                'outcome',
                'user',
                'target',
                'policy',
                'request',
                'detail',
            ],
            ...events.map(event => [
                event.time.toISOString(),
                event.refused ? 'refused' : 'would refuse',
                event.user,
                event.target,
                event.policy,
                event.request,
                event.detail,
            ]),
        ]
        downloadBlob(
            `${rows.map(row => row.map(cell).join(',')).join('\r\n')}\r\n`,
            `warpgate-refusals-${days}d.csv`,
        )
    }
</script>

<Modal bind:open title="Refusals" size="lg">
    <div class="report">
        <Select
            label="From the last"
            options={[
                { value: '1', label: '24 hours' },
                { value: '7', label: '7 days' },
                { value: '30', label: '30 days' },
                { value: '90', label: '90 days' },
            ]}
            bind:value={days}
        />
        {#if error}
            <Callout tone="danger" title="Could not read the audit log">
                {error}
            </Callout>
        {/if}
        {#if loading}
            <SkeletonRow rows={4} columns={[2, 1, 1, 2]} />
        {:else if !events.length}
            <p class="muted">Nothing was refused in this time.</p>
        {:else}
            {#if capped}
                <Callout tone="warning">
                    There is more than this: only the newest {MOST} audit
                    entries were read.
                </Callout>
            {/if}
            <div class="scroll">
                <table>
                    <thead>
                        <tr>
                            <th scope="col">Policy</th>
                            <th scope="col">Refused</th>
                            <th scope="col">Would refuse</th>
                            <th scope="col">Users</th>
                            <th scope="col">Last</th>
                        </tr>
                    </thead>
                    <tbody>
                        {#each byPolicy as row (row.policy)}
                            <tr>
                                <td><strong>{row.policy}</strong></td>
                                <td>{row.refused}</td>
                                <td>{row.monitored}</td>
                                <td>{row.users.join(', ')}</td>
                                <td>{row.last.toLocaleString()}</td>
                            </tr>
                        {/each}
                    </tbody>
                </table>
            </div>
            <h3>Latest</h3>
            <div class="scroll">
                <table>
                    <thead>
                        <tr>
                            <th scope="col">Time</th>
                            <th scope="col">User and target</th>
                            <th scope="col">Request</th>
                            <th scope="col">Outcome</th>
                        </tr>
                    </thead>
                    <tbody>
                        {#each events.slice(0, LISTED) as event}
                            <tr>
                                <td>{event.time.toLocaleString()}</td>
                                <td>
                                    {event.user}
                                    <div class="muted">{event.target}</div>
                                </td>
                                <td>
                                    {event.request}
                                    <div class="muted">{event.detail}</div>
                                </td>
                                <td>
                                    <Badge
                                        tone={event.refused
                                            ? 'danger'
                                            : 'warning'}
                                    >
                                        {event.refused
                                            ? 'Refused'
                                            : 'Would refuse'}
                                    </Badge>
                                </td>
                            </tr>
                        {/each}
                    </tbody>
                </table>
            </div>
        {/if}
    </div>

    {#snippet footer()}
        <Button variant="ghost" onclick={() => (open = false)}>Close</Button>
        <Button
            variant="primary"
            disabled={loading || !events.length}
            onclick={download}
        >
            Download CSV
        </Button>
    {/snippet}
</Modal>

<style>
    .report {
        display: flex;
        flex-direction: column;
        gap: var(--wg-space-md);
    }

    .scroll {
        overflow-x: auto;
    }

    table {
        width: 100%;
        border-collapse: collapse;
        font: var(--wg-text-body-md);
    }

    th,
    td {
        padding: var(--wg-space-xs) var(--wg-space-sm);
        text-align: start;
        vertical-align: top;
        border-bottom: 1px solid var(--wg-border);
    }

    h3 {
        margin: 0;
        font: var(--wg-text-label-md);
    }

    p {
        margin: 0;
    }

    .muted {
        color: var(--wg-text-muted);
    }
</style>
