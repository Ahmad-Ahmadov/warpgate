import type { Recording } from 'admin/lib/api'
import { LiveRecordingStream } from 'common/liveRecordingStream'

/** A `data.ndjson` line of an HTTP recording: one request, as the recorder wrote it. */
export interface ActivityLine {
    time: string
    /** A `gap` is not a request: `missed` of them were left out around then. */
    kind: 'page' | 'request' | 'websocket' | 'gap'
    missed?: number
    method: string
    path: string
    status?: number
    duration_ms: number
    sent?: number
    received: number
    redirect?: string
    left?: boolean
    note?: string
}

export interface ActivityHandlers {
    /** Each line once, the stored ones first. */
    add: (lines: ActivityLine[]) => void
    /** Whether more are still coming. */
    live: (live: boolean) => void
}

/** How long to wait for the live stream before showing what is stored. */
const STREAM_WAIT_MS = 5000

/**
 * Reads a recording's requests, and goes on adding them while it is being made,
 * until `stopped` is aborted.
 */
export async function followActivity(
    recording: Recording,
    handlers: ActivityHandlers,
    stopped: AbortSignal,
): Promise<void> {
    const base = `/@warpgate/admin/api/recordings/${recording.id}`
    let subscribed = () => {}
    const ready = new Promise<void>(resolve => {
        subscribed = resolve
        setTimeout(resolve, STREAM_WAIT_MS)
    })
    const stream = new LiveRecordingStream(
        `wss://${location.host}${base}/stream`,
        {
            onNext: item => handlers.add([item as ActivityLine]),
            onStart: live => {
                handlers.live(live)
                subscribed()
            },
            onEnd: () => handlers.live(false),
        },
    )
    stopped.addEventListener('abort', () => stream.close())
    stream.arm()

    // Subscribed before the stored part is read, so that nothing falls between
    await ready
    const response = await fetch(`${base}/data`, {
        headers: { Range: 'bytes=0-' },
        signal: stopped,
    })
    let length = 0
    // 416: nothing has been written yet
    if (response.status !== 416) {
        if (!response.ok) {
            throw new Error(`${response.status} ${response.statusText}`)
        }
        const bytes = await response.arrayBuffer()
        length = bytes.byteLength
        handlers.add(parseLines(new TextDecoder().decode(bytes)))
    }
    await stream.splice(length)
}

// The last line of a live recording can be only partly written: the stream has it
function parseLines(text: string): ActivityLine[] {
    const lines: ActivityLine[] = []
    for (const line of text.split('\n')) {
        try {
            lines.push(JSON.parse(line) as ActivityLine)
        } catch {
            // Blank, or not yet whole
        }
    }
    return lines
}

/** What the user did, as against what their pages loaded by themselves. */
export function isAction(line: ActivityLine): boolean {
    return (
        line.kind !== 'request' ||
        !['GET', 'HEAD', 'OPTIONS'].includes(line.method) ||
        line.left === true ||
        line.note !== undefined ||
        (line.status ?? 0) >= 400
    )
}

export function formatSize(bytes: number): string {
    if (bytes < 1024) {
        return `${bytes} B`
    }
    if (bytes < 1024 * 1024) {
        return `${(bytes / 1024).toFixed(1)} KB`
    }
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

export function formatTook(milliseconds: number): string {
    if (milliseconds < 1000) {
        return `${milliseconds} ms`
    }
    if (milliseconds < 60_000) {
        return `${(milliseconds / 1000).toFixed(1)} s`
    }
    return `${Math.floor(milliseconds / 60_000)} min ${Math.round((milliseconds % 60_000) / 1000)} s`
}
