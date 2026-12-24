<script lang="ts">
    /**
     * What an SSH connection may do. Everything that is not switched on or
     * listed is refused, so the form reads as a list of permissions.
     */
    import { type SshControlRules, SshExecMode } from 'admin/lib/api'
    import Callout from 'ui/Callout.svelte'
    import Select from 'ui/Select.svelte'
    import Textarea from 'ui/Textarea.svelte'
    import Toggle from 'ui/Toggle.svelte'
    import { linesToList, listToLines } from './commandControl'

    interface Props {
        rules: SshControlRules
    }

    let { rules = $bindable() }: Props = $props()

    // The text fields keep what was typed; the rules get the entries in it.
    let commands = $state(listToLines(rules.exec.commands))
    let denied = $state(listToLines(rules.exec.denied))
    let env = $state(listToLines(rules.env))

    $effect(() => {
        rules.exec.commands =
            rules.exec.mode === SshExecMode.List ? linesToList(commands) : []
        rules.exec.denied =
            rules.exec.mode === SshExecMode.None ? [] : linesToList(denied)
        rules.env = linesToList(env)
    })

    const FORWARDING = [
        {
            key: 'local',
            label: 'Local port forwarding',
            hint: 'Reach other hosts through the target (ssh -L, -D, -W, -J).',
        },
        {
            key: 'remote',
            label: 'Remote port forwarding',
            hint: 'Listen on the target and send traffic back (ssh -R).',
        },
        {
            key: 'socket',
            label: 'Unix socket forwarding',
            hint: 'To and from sockets on the target.',
        },
        {
            key: 'agent',
            label: 'Agent forwarding',
            hint: 'Let the target use the keys of the SSH agent (ssh -A).',
        },
        {
            key: 'x11',
            label: 'X11 forwarding',
            hint: 'Graphical programs (ssh -X).',
        },
    ] as const
</script>

<div class="group">
    <Toggle
        label="Interactive shell"
        checked={rules.shell ?? false}
        onchange={value => (rules.shell = value)}
        hint="Including the web terminal."
    />
    {#if rules.shell}
        <Callout tone="warning">
            A shell runs anything that is typed into it. The command rules below
            only limit commands run on their own, like
            <code>ssh host command</code>.
        </Callout>
    {:else}
        <p class="hint">
            Without a shell, the people covered cannot use the web terminal.
        </p>
    {/if}
    <Toggle
        label="File transfer (SFTP)"
        checked={rules.sftp ?? false}
        onchange={value => (rules.sftp = value)}
        hint="Reads and writes whatever the account can. scp from recent clients uses it too."
    />
</div>

<div class="group">
    <Select
        label="Commands run on their own"
        options={[
            { value: SshExecMode.None, label: 'None' },
            { value: SshExecMode.List, label: 'Only the ones listed' },
            { value: SshExecMode.Any, label: 'Any, except the denied ones' },
        ]}
        bind:value={rules.exec.mode}
    />
    {#if rules.exec.mode === SshExecMode.List}
        <Textarea
            label="Allowed commands"
            rows={5}
            bind:value={commands}
            placeholder={'systemctl status nginx\njournalctl -u nginx -n 100'}
            hint="One command per line, matched exactly: the same command with another space or argument is refused."
        />
    {/if}
    {#if rules.exec.mode !== SshExecMode.None}
        <Textarea
            label="Denied commands"
            rows={3}
            bind:value={denied}
            hint="One command per line, matched exactly. A denied command stays refused."
        />
    {/if}
    {#if rules.exec.mode === SshExecMode.Any && linesToList(denied).length}
        <Callout tone="warning">
            A deny list catches mistakes, not intent: the same command written
            differently is not matched. To restrict what can run, list what is
            allowed instead.
        </Callout>
    {/if}
</div>

<div class="group">
    <h4>Forwarding</h4>
    <div class="switches">
        {#each FORWARDING as item (item.key)}
            <Toggle
                label={item.label}
                checked={rules.forwarding[item.key] ?? false}
                onchange={value => (rules.forwarding[item.key] = value)}
                hint={item.hint}
            />
        {/each}
    </div>
</div>

<div class="group">
    <Textarea
        label="Environment variables the client may set"
        rows={2}
        bind:value={env}
        placeholder={'LANG\nLC_*'}
        hint="One per line: a name, or the start of one followed by *. Variables like LD_PRELOAD or BASH_ENV can change what a command does."
    />
</div>

<style>
    .group {
        display: flex;
        flex-direction: column;
        gap: var(--wg-space-md);
    }

    .group + .group {
        padding-top: var(--wg-space-md);
    }

    .switches {
        display: grid;
        grid-template-columns: 1fr 1fr;
        gap: var(--wg-space-md);
    }

    h4 {
        margin: 0;
        font: var(--wg-text-label-md);
    }

    .hint {
        margin: 0;
        font: var(--wg-text-label-md);
        color: var(--wg-text-subtle);
    }

    @media (max-width: 640px) {
        .switches {
            grid-template-columns: 1fr;
        }
    }
</style>
