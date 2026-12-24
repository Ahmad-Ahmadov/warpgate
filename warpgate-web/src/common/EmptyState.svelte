<script lang="ts">
    export let title: string
    export let hint = ''
</script>

<div class="empty-state">
    <h2>{title}</h2>
    {#if hint}
        <p>{hint}</p>
    {/if}
</div>

<style>
    /* Matches ui/EmptyState: dimmed by colour, not opacity, so it stays
       readable on both themes. */
    .empty-state {
        display: flex;
        flex-direction: column;
        align-items: center;
        gap: var(--wg-space-xs);
        padding: var(--wg-space-3xl) var(--wg-space-lg);
        text-align: center;
    }

    h2 {
        margin: 0;
        font: var(--wg-text-headline-md);
        color: var(--wg-text);
    }

    p {
        margin: 0;
        max-width: 44ch;
        font: var(--wg-text-body-md);
        color: var(--wg-text-muted);
    }
</style>
