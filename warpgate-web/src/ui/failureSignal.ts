/**
 * Counts errors that have been put into words for the reader.
 *
 * A handler that catches its own error to show it inline returns normally, so
 * this is how the button that ran it learns that it failed and does not draw a
 * tick over the message.
 */
let failures = 0

export function reportFailure(): void {
    failures++
}

export function failureCount(): number {
    return failures
}
