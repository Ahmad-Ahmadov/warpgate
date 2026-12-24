/**
 * A yes-or-no question before an action, for the places that have a single
 * button and no dialog of their own. `ConfirmHost` draws it.
 */
export interface ConfirmRequest {
    title: string
    body: string
    confirmLabel: string
    /** `primary` when going ahead removes nothing. */
    tone?: 'destructive' | 'primary'
    run: () => unknown | Promise<unknown>
}

export const confirmState = $state<{ current: ConfirmRequest | null }>({
    current: null,
})

export function askToConfirm(request: ConfirmRequest): void {
    confirmState.current = request
}
