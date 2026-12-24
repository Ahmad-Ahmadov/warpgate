import * as admin from 'admin/lib/api'
import * as gw from 'gateway/lib/api'
import { reportFailure } from 'ui/failureSignal'

// The status an API error carried, for callers that can say something better
// than the response body about a particular one.
export function errorStatus(err: unknown): number | undefined {
    return (err as { response?: Response } | undefined)?.response?.status
}

// A response body can be read once, and the same error can be asked about twice.
const described = new WeakMap<object, Promise<string>>()

export function wasDescribed(err: unknown): boolean {
    return typeof err === 'object' && err !== null && described.has(err)
}

export function stringifyError(err: unknown): Promise<string> {
    reportFailure()
    if (typeof err !== 'object' || err === null) {
        return describe(err)
    }
    let message = described.get(err)
    if (!message) {
        message = describe(err)
        described.set(err, message)
    }
    return message
}

async function describe(err: unknown): Promise<string> {
    if (err instanceof gw.ResponseError) {
        return gw.stringifyError(err)
    }
    if (err instanceof admin.ResponseError) {
        return admin.stringifyError(err)
    }
    // A message thrown deliberately is already written for the reader; the
    // `Error:` prefix `String()` adds is noise.
    if (err instanceof Error) {
        return err.message
    }
    return String(err)
}
