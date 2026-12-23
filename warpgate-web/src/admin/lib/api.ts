import { apiErrorRedirectMiddleware } from 'common/apiErrorRedirect'
import {
    Configuration,
    DefaultApi,
    type ResponseError,
} from './api-client/dist'

const configuration = new Configuration({
    basePath: '/@warpgate/admin/api',
    middleware: [apiErrorRedirectMiddleware],
})

export const api = new DefaultApi(configuration)
export * from './api-client'

export async function stringifyError(err: ResponseError): Promise<string> {
    // Not every failure carries a body (a bare 404 is the common one), and an
    // empty message tells the reader less than the status.
    const body = unquote(await err.response.text())
    // A rejected field comes back as its name and nothing else.
    if (err.response.status === 400 && /^[a-z]+(_[a-z]+)*$/.test(body)) {
        return `The value of “${body.replaceAll('_', ' ')}” was not accepted.`
    }
    return body || `${err.response.status} ${err.response.statusText}`
}

/** Most messages arrive as a JSON string; show the words, not the quoting. */
function unquote(body: string): string {
    if (body.startsWith('"')) {
        try {
            return String(JSON.parse(body))
        } catch {
            return body
        }
    }
    return body
}
