<script lang="ts">
    /**
     * HTTP target options — screen 4c.
     *
     * TLS lives here, with protocol context, per the earlier decision to drop
     * it from the Targets list: it is a per-protocol field inside the
     * TargetOptions union, not a uniform column.
     *
     * `externalHost` is normalised to undefined on save by the parent, which
     * is why an empty string here is fine.
     */
    import {
        PostQuantumTargetProtocol,
        type TargetOptionsTargetHTTPOptions,
    } from 'admin/lib/api'
    import InfoBox from 'common/InfoBox.svelte'
    import { serverInfo } from 'gateway/lib/store'
    import Input from 'ui/Input.svelte'
    import TokenInput from 'ui/TokenInput.svelte'
    import TlsConfiguration from '../TlsConfiguration.svelte'
    import HeadersEditor from './HeadersEditor.svelte'

    interface Props {
        options: TargetOptionsTargetHTTPOptions
    }

    let { options = $bindable() }: Props = $props()

    /** Why `token` is not a host or host:port, or nothing when it is one. */
    function notAnAddress(token: string): string | undefined {
        let url: URL
        try {
            url = new URL(token.includes('://') ? token : `http://${token}`)
        } catch {
            return 'Enter a hostname, or host:port'
        }
        if (url.pathname !== '/' || url.search || url.username) {
            return 'Enter only the address, without a path'
        }
        return undefined
    }
</script>

<h5>Connection</h5>

<Input
    label="Target URL"
    mono
    placeholder="https://internal.example.com"
    bind:value={options.url}
/>

<TlsConfiguration
    bind:value={options.tls}
    subject="this target"
    protocol={PostQuantumTargetProtocol.Http}
/>

<h5>Domain binding</h5>

<Input
    label="Bind to a domain"
    mono
    disabled={!$serverInfo?.externalHost}
    placeholder={$serverInfo?.externalHost
        ? `foo.${$serverInfo.externalHost}`
        : undefined}
    hint="Serve this target on its own hostname instead of a path under the portal."
    bind:value={options.externalHost}
/>

{#if !$serverInfo?.externalHost}
    <InfoBox>
        Domain binding requires either the <code>external_host</code> option to
        be set, or a usable <code>Host</code> header.
    </InfoBox>
{/if}

<InfoBox variant="warning">
    Unless you fully trust this target, you should use
    <a
        href="https://warpgate.null.page/http-domain-binding/"
        target="_blank"
        rel="noreferrer"
        >domain binding</a
    >. It protects you from untrusted JavaScript sending API requests to
    Warpgate's own API on the same HTTP origin.
</InfoBox>

<h5>Redirects</h5>

<TokenInput
    label="Other addresses of this application"
    placeholder="app.example.com"
    hint="Redirects, links and buttons that lead to one of these stay on Warpgate. If pages use the target's own hostname, list it too. Users of the target can see this list. Write host or host:port."
    validate={notAnAddress}
    bind:tokens={
        () => options.redirectHosts ?? [],
        value => {
            options.redirectHosts = value
        }
    }
/>

<h5>Additional headers</h5>

<HeadersEditor bind:value={options.headers} />

<style>
    h5 {
        margin: var(--wg-space-xl) 0 var(--wg-space-md);
        font: var(--wg-text-label-md);
        color: var(--wg-text-muted);
    }

    h5:first-child {
        margin-top: 0;
    }
</style>
