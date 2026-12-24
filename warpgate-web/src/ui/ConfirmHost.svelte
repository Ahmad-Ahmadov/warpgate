<script lang="ts">
    import ConfirmDialog from './ConfirmDialog.svelte'
    import { confirmState } from './confirm.svelte'

    const request = $derived(confirmState.current)
</script>

{#if request}
    <ConfirmDialog
        bind:open={
            () => true,
            open => {
                if (!open) {
                    confirmState.current = null
                }
            }
        }
        title={request.title}
        confirmLabel={request.confirmLabel}
        tone={request.tone}
        onconfirm={request.run}
        oncancel={() => (confirmState.current = null)}
    >
        <p>{request.body}</p>
    </ConfirmDialog>
{/if}
