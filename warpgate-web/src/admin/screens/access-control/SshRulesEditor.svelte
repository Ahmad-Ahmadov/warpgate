<script lang="ts">
    /**
     * What an SSH connection may do. Everything that is not switched on or
     * listed is refused, so the form reads as a list of permissions.
     */
    import { type SshControlRules, SshExecMode } from 'admin/lib/api'
    import Button from 'ui/Button.svelte'
    import Callout from 'ui/Callout.svelte'
    import Select from 'ui/Select.svelte'
    import Textarea from 'ui/Textarea.svelte'
    import Toggle from 'ui/Toggle.svelte'
    import {
        escapingPrograms,
        linesToList,
        listToLines,
    } from './commandControl'

    interface Props {
        rules: SshControlRules
    }

    let { rules = $bindable() }: Props = $props()

    // The text fields keep what was typed; the rules get the entries in it.
    let commands = $state(listToLines(rules.exec.commands))
    let patterns = $state(listToLines(rules.exec.patterns))
    let denied = $state(listToLines(rules.exec.denied))
    let deniedPrograms = $state(listToLines(rules.exec.deniedPrograms))
    let env = $state(listToLines(rules.env))
    let directories = $state(listToLines(rules.consoleDirectories))
    let sftpPaths = $state(listToLines(rules.sftpPaths))
    let sftpDenied = $state(listToLines(rules.sftpDeniedPaths))

    // What a command mode has no use for is left out of what is saved.
    $effect(() => {
        const mode = rules.exec.mode
        rules.exec.commands =
            mode === SshExecMode.List ? linesToList(commands) : []
        rules.exec.patterns =
            mode === SshExecMode.List ? linesToList(patterns) : []
        rules.exec.denied =
            mode === SshExecMode.None ? [] : linesToList(denied)
        rules.exec.deniedPrograms =
            mode === SshExecMode.None ? [] : linesToList(deniedPrograms)
        if (mode !== SshExecMode.List) {
            rules.exec.pipes = false
            rules.exec.sequences = false
        }
        if (mode === SshExecMode.None) {
            rules.exec.sudo = false
        }
        rules.env = linesToList(env)
        // Only the restricted shell has a `cd` to limit.
        rules.consoleDirectories = rules.console ? linesToList(directories) : []
    })

    // Limits are only saved while there is file transfer to hold to them.
    $effect(() => {
        const sftp = rules.sftp
        if (!sftp) {
            rules.sftpReadOnly = false
        }
        rules.sftpPaths = sftp ? linesToList(sftpPaths) : []
        rules.sftpDeniedPaths = sftp ? linesToList(sftpDenied) : []
    })

    const filesLimited = $derived(
        !!rules.sftp &&
            (!!rules.sftpReadOnly ||
                linesToList(sftpPaths).length > 0 ||
                linesToList(sftpDenied).length > 0),
    )

    const escaping = $derived(
        rules.exec.mode === SshExecMode.List
            ? escapingPrograms([
                  ...linesToList(commands),
                  ...linesToList(patterns),
              ])
            : [],
    )
    /**
     * Denied commands of one word. Each refuses the program only when nothing
     * follows it, which is rarely what was meant.
     */
    const bareDenied = $derived(
        rules.exec.mode === SshExecMode.None
            ? []
            : linesToList(denied).filter(entry => !/\s/.test(entry)),
    )
    function denyAsPrograms() {
        const moved = new Set(bareDenied)
        const programs = bareDenied
            .map(entry => entry.slice(entry.lastIndexOf('/') + 1))
            .filter(program => program !== '')
        deniedPrograms = listToLines([
            ...new Set([...linesToList(deniedPrograms), ...programs]),
        ])
        denied = listToLines(
            linesToList(denied).filter(entry => !moved.has(entry)),
        )
    }

    /** Some rule is about words and operators, so commands have to be read. */
    const reads = $derived(
        (rules.exec.mode === SshExecMode.List &&
            (linesToList(patterns).length > 0 ||
                rules.exec.pipes ||
                rules.exec.sequences ||
                rules.exec.sudo)) ||
            (rules.exec.mode !== SshExecMode.None &&
                linesToList(deniedPrograms).length > 0) ||
            (rules.exec.mode !== SshExecMode.Any &&
                (rules.exec.scpDownload || rules.exec.scpUpload)),
    )

    const JOINING = [
        { key: 'pipes', label: 'Pipes', hint: 'Allowed commands joined with |' },
        {
            key: 'sequences',
            label: 'Sequences',
            hint: 'Allowed commands joined with ;, && or ||',
        },
    ] as const
    const SCP = [
        {
            key: 'scpDownload',
            label: 'scp download',
            hint: 'From the target, with the legacy protocol (scp -O).',
        },
        {
            key: 'scpUpload',
            label: 'scp upload',
            hint: 'To the target, with the legacy protocol (scp -O).',
        },
    ] as const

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
        onchange={value => {
            rules.shell = value
            if (value) {
                rules.console = false
            }
        }}
        hint="Including the web terminal."
    />
    {#if rules.shell}
        <Callout tone="warning">
            A shell runs anything that is typed into it. The command rules below
            only limit commands run on their own, like
            <code>ssh host command</code>.
            {#if rules.exec.denied?.length || rules.exec.deniedPrograms?.length}
                What you deny below can still be typed in the shell. To check
                what is typed, switch this off and turn on the restricted shell.
            {/if}
        </Callout>
    {:else}
        <Toggle
            label="Restricted shell"
            checked={rules.console ?? false}
            onchange={value => (rules.console = value)}
            hint="Offered in place of a shell, also in the web terminal. Warpgate shows the prompt, checks each line against the commands below and runs it on its own. help and Tab show people what is allowed, so keep passwords out of the commands listed."
        />
        {#if rules.console}
            <Textarea
                label="Directories cd may move into"
                rows={2}
                bind:value={directories}
                placeholder={'/var/log\n/srv/app'}
                hint="One absolute path per line, with everything under it; / is anywhere. Leave empty to keep every command in the home directory. Relative paths in allowed commands then apply in these too. Needs “POSIX shell” on the target."
            />
        {:else}
            <p class="hint">
                Without a shell of either kind, the people covered cannot use
                the web terminal.
            </p>
        {/if}
    {/if}
    <Toggle
        label="File transfer (SFTP)"
        checked={rules.sftp ?? false}
        onchange={value => (rules.sftp = value)}
        hint="Reads and writes whatever the account can, unless limited below. scp from recent clients uses it too."
    />
    {#if !rules.sftp && (rules.shell || rules.exec.mode !== SshExecMode.None)}
        <p class="hint">
            With file transfer off, a shell and commands work only on targets
            with “POSIX shell” switched on.
        </p>
    {/if}
    {#if rules.sftp}
        <Toggle
            label="Read-only file transfer"
            checked={rules.sftpReadOnly ?? false}
            onchange={value => (rules.sftpReadOnly = value)}
            hint="Files can be listed and downloaded, not uploaded, changed, moved or removed."
        />
        <Textarea
            label="Allowed paths"
            rows={2}
            bind:value={sftpPaths}
            placeholder={'/srv/app\n/var/log/nginx'}
            hint="One absolute path per line, with everything under it. Leave empty for anywhere. Write them without links: a path is judged by where it leads."
        />
        <Textarea
            label="Denied paths"
            rows={2}
            bind:value={sftpDenied}
            placeholder={'/srv/app/secrets'}
            hint="One absolute path per line, also inside allowed ones. The case has to match."
        />
        {#if filesLimited && (rules.shell || rules.exec.mode !== SshExecMode.None || rules.exec.scpDownload || rules.exec.scpUpload)}
            <Callout tone="warning">
                These limits hold SFTP only. A shell, commands and legacy scp
                reach the same files without them, and work here only on targets
                with “POSIX shell” switched on.
            </Callout>
        {/if}
    {/if}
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
            rows={4}
            bind:value={commands}
            placeholder={'systemctl status nginx\njournalctl -u nginx -n 100'}
            hint="One command per line, matched exactly: the same command with another space or argument is refused."
        />
        <Textarea
            label="Allowed patterns"
            rows={4}
            bind:value={patterns}
            placeholder={'systemctl status *\njournalctl -u nginx **\ncat /var/log/nginx/*'}
            hint="A program and its arguments. * is one value that is not an option, start* a value beginning so (without ..), ** at the end anything."
        />
        <div class="switches">
            {#each JOINING as item (item.key)}
                <Toggle
                    label={item.label}
                    checked={rules.exec[item.key] ?? false}
                    onchange={value => (rules.exec[item.key] = value)}
                    hint={item.hint}
                />
            {/each}
        </div>
    {/if}
    {#if rules.exec.mode !== SshExecMode.None}
        <Textarea
            label="Denied commands"
            rows={2}
            bind:value={denied}
            hint="Whole command lines, one per line: “systemctl stop nginx” refuses that line, not “systemctl stop sshd”. On a target with a POSIX shell, writing it differently is refused too."
        />
        {#if bareDenied.length}
            <Callout tone="warning">
                As a denied command, <code>{bareDenied[0]}</code> refuses only
                that word alone: <code>{bareDenied[0]} -f file</code> still runs.
                To refuse every use of
                <code>{bareDenied.join(', ')}</code>, deny
                {bareDenied.length === 1 ? 'it as a program' : 'them as programs'}.
                {#snippet actions()}
                    <Button size="compact" onclick={denyAsPrograms}>
                        Move to denied programs
                    </Button>
                {/snippet}
            </Callout>
        {/if}
        <Textarea
            label="Denied programs"
            rows={2}
            bind:value={deniedPrograms}
            placeholder={'rm\nshutdown'}
            hint="Program names, whatever path they are run by. A command that cannot be read is refused."
        />
        <Toggle
            label="sudo"
            checked={rules.exec.sudo ?? false}
            onchange={value => (rules.exec.sudo = value)}
            hint="Allowed commands may be run as sudo -n <command>. Other uses of sudo, and su, are refused wherever commands are read."
        />
    {/if}
    {#if rules.exec.mode !== SshExecMode.Any}
        <div class="switches">
            {#each SCP as item (item.key)}
                <Toggle
                    label={item.label}
                    checked={rules.exec[item.key] ?? false}
                    onchange={value => (rules.exec[item.key] = value)}
                    hint={item.hint}
                />
            {/each}
        </div>
    {/if}
    {#if reads}
        <p class="hint">
            These rules need the command read, so the target must have “POSIX
            shell” on. Plain words, quotes and the operators you allow are
            understood; variables, globs, substitutions and redirections are
            refused.
        </p>
    {/if}
    {#if escaping.length}
        <Callout tone="warning">
            <code>{escaping.join(', ')}</code> can run other programs from
            inside, so allowing {escaping.length === 1 ? 'it' : 'them'} allows
            more than is listed here.
        </Callout>
    {/if}
    {#if rules.exec.mode === SshExecMode.Any && (linesToList(denied).length || linesToList(deniedPrograms).length)}
        <Callout tone="warning">
            A deny list catches mistakes, not intent: variables, redirections
            or a program that runs others get round it. To restrict what can
            run, list what is allowed instead.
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
