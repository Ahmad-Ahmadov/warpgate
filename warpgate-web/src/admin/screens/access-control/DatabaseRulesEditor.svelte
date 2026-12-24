<script lang="ts">
    /** The rules of a database control policy: what queries a connection may send. */
    import {
        type DatabaseControlRules,
        SqlCopyMode,
        SqlFunctionMode,
        type SqlStatementKind,
    } from 'admin/lib/api'
    import Callout from 'ui/Callout.svelte'
    import Select from 'ui/Select.svelte'
    import Textarea from 'ui/Textarea.svelte'
    import Toggle from 'ui/Toggle.svelte'
    import { linesToList, listToLines, SQL_STATEMENTS } from './commandControl'

    interface Props {
        rules: DatabaseControlRules
    }

    let { rules = $bindable() }: Props = $props()

    let databases = $state(listToLines(rules.databases))
    let extra = $state(listToLines(rules.functions.extra))
    let denied = $state(listToLines(rules.tables.deny))

    $effect(() => {
        rules.databases = linesToList(databases)
        rules.functions.extra = linesToList(extra)
        rules.tables.deny = linesToList(denied)
    })

    function allow(kind: SqlStatementKind, allowed: boolean) {
        const others = (rules.statements ?? []).filter(item => item !== kind)
        rules.statements = allowed ? [...others, kind] : others
    }

    /** Read-only leaves no room for anything that writes, so it is dropped. */
    function setReadOnly(readOnly: boolean) {
        rules.readOnly = readOnly
        if (!readOnly) {
            return
        }
        rules.statements = (rules.statements ?? []).filter(kind =>
            SQL_STATEMENTS.some(item => item.kind === kind && !item.writes),
        )
        if (rules.copy === SqlCopyMode.In) {
            rules.copy = SqlCopyMode.Deny
        } else if (rules.copy === SqlCopyMode.Both) {
            rules.copy = SqlCopyMode.Out
        }
    }

    const copyOptions = $derived(
        [
            { value: SqlCopyMode.Deny, label: 'Not allowed' },
            { value: SqlCopyMode.Out, label: 'Out of the database' },
            { value: SqlCopyMode.In, label: 'Into the database' },
            { value: SqlCopyMode.Both, label: 'Both ways' },
        ].filter(
            option =>
                !rules.readOnly ||
                option.value === SqlCopyMode.Deny ||
                option.value === SqlCopyMode.Out,
        ),
    )
</script>

<div class="group">
    <Callout tone="warning">
        This is a guardrail. It reads queries without the database’s own
        grammar, and views and functions reach data without naming it. Give the
        account on the target only the rights it needs.
    </Callout>
    <Toggle
        label="Read-only"
        checked={rules.readOnly ?? false}
        onchange={setReadOnly}
        hint="Nothing may change data or objects."
    />
    {#each SQL_STATEMENTS as item (item.kind)}
        {#if !rules.readOnly || !item.writes}
            <Toggle
                label={item.label}
                checked={rules.statements?.includes(item.kind) ?? false}
                onchange={value => allow(item.kind, value)}
                hint={item.hint}
            />
        {/if}
    {/each}
    <Select
        label="Functions"
        options={[
            {
                value: SqlFunctionMode.SafeList,
                label: 'Only ones known to be harmless',
            },
            { value: SqlFunctionMode.Any, label: 'Any function' },
        ]}
        bind:value={rules.functions.mode}
    />
    {#if rules.functions.mode === SqlFunctionMode.Any}
        <p class="hint">
            A function can do what the statement calling it may not.
        </p>
    {:else}
        <Textarea
            label="More functions"
            rows={2}
            bind:value={extra}
            hint="One per line, as name or schema.name."
        />
    {/if}
    <Textarea
        label="Databases"
        rows={2}
        bind:value={databases}
        hint="One per line. Leave empty for any database."
    />
    <Textarea
        label="Denied tables"
        rows={2}
        bind:value={denied}
        hint="One per line: table, schema.table or schema.*. On PostgreSQL, schema.* only catches names that include the schema."
    />
    <Select
        label="COPY (PostgreSQL)"
        options={copyOptions}
        bind:value={rules.copy}
    />
    <details>
        <summary>A read-only account for the target</summary>
        <pre>-- PostgreSQL
CREATE ROLE reader LOGIN PASSWORD '...';
GRANT CONNECT ON DATABASE app TO reader;
GRANT USAGE ON SCHEMA public TO reader;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO reader;

-- MySQL
CREATE USER 'reader'@'%' IDENTIFIED BY '...';
GRANT SELECT, SHOW VIEW ON app.* TO 'reader'@'%';</pre>
    </details>
</div>

<style>
    .group {
        display: flex;
        flex-direction: column;
        gap: var(--wg-space-md);
    }

    details {
        font: var(--wg-text-label-md);
        color: var(--wg-text-subtle);
    }

    pre {
        overflow-x: auto;
    }

    .hint {
        margin: 0;
        font: var(--wg-text-label-md);
        color: var(--wg-text-subtle);
    }
</style>
