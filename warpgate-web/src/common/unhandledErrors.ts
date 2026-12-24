import * as admin from 'admin/lib/api'
import * as gw from 'gateway/lib/api'
import { toast } from 'ui/toasts.svelte'
import { stringifyError, wasDescribed } from './errors'

/**
 * The last resort for an API call nobody caught: without it the click does
 * nothing visible, or flashes a cross with no reason.
 */
export function reportUnhandledApiErrors(): void {
    window.addEventListener('unhandledrejection', async event => {
        const reason: unknown = event.reason
        const fromApi =
            reason instanceof admin.ResponseError ||
            reason instanceof gw.ResponseError ||
            (reason instanceof Error && reason.name === 'FetchError')
        // A handler that described the error has already shown it. A 401 is on
        // its way to the sign-in page.
        if (
            !fromApi ||
            wasDescribed(reason) ||
            (reason as { response?: Response }).response?.status === 401
        ) {
            return
        }
        event.preventDefault()
        toast.error('That did not work', {
            detail: await stringifyError(reason),
        })
    })
}
