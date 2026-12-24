<script lang="ts">
    /**
     * Says that GitOps manages an object, and lets an administrator take it back.
     *
     * Upstream builds this on sveltestrap's Dropdown, which this fork removed, so it is
     * built on ui/Menu.
     */
    import type { Provider } from 'admin/lib/api'
    import { adminPermissions } from 'admin/lib/store'
    import { stringifyError } from 'common/errors'
    import { askToConfirm } from 'ui/confirm.svelte'
    import Menu from 'ui/Menu.svelte'

    interface Props {
        provider?: Provider
        class?: string
        /** Release and reloads object in parent view */
        release: () => Promise<unknown>
    }

    let { provider, class: className = '', release }: Props = $props()

    let error: string | undefined = $state()

    function confirmRelease() {
        askToConfirm({
            title: 'Release this object?',
            body: 'It becomes editable here. If the GitOps source still contains it, future syncs will fail until it is removed there or marked with adopt_existing.',
            confirmLabel: 'Release',
            tone: 'primary',
            run: releaseObject,
        })
    }

    async function releaseObject() {
        error = undefined
        try {
            await release()
        } catch (err) {
            error = await stringifyError(err)
        }
    }
</script>

{#if provider}
    <Menu
        class={className}
        label="Managed by {provider.label}"
        triggerLabel="Managed by {provider.label}"
        triggerIcon="chevron"
        align="start"
        groups={[
            {
                items: [
                    {
                        id: 'release',
                        label: 'Release',
                        disabled: !$adminPermissions.gitopsManage,
                        onselect: confirmRelease,
                    },
                ],
            },
        ]}
    />
{/if}
{#if error}
    <div class="text-danger small">{error}</div>
{/if}
