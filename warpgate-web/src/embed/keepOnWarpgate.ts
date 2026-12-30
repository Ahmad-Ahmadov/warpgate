// An application often sends the browser to its own address by means Warpgate
// never sees as a redirect: a script, a link, a form. The gateway tells the page
// what those addresses are, and what heads for one of them stays on Warpgate.
// This keeps a user from leaving by accident. It is not access control: the
// address can still be typed.

interface NavigateLike extends Event {
    destination: { url: string }
    downloadRequest: string | null
    formData: FormData | null
    navigationType: string
}

/** The `host` and `host:port` entries the gateway wrote into the page. */
function readAddresses(): Set<string> {
    const meta = document.querySelector<HTMLMetaElement>(
        'meta[name="warpgate-own-addresses"]',
    )
    return new Set(meta?.content.split(',').filter(Boolean))
}

export function keepOnWarpgate(addresses = readAddresses()) {
    if (!addresses.size) {
        return
    }

    /** The same place on Warpgate, or `null` if `target` is not the application. */
    function onWarpgate(target: string | URL): string | null {
        let url: URL
        try {
            url = new URL(target, document.baseURI)
        } catch {
            return null
        }
        if (
            (url.protocol !== 'http:' && url.protocol !== 'https:') ||
            url.origin === location.origin
        ) {
            return null
        }
        const port = url.port || (url.protocol === 'https:' ? '443' : '80')
        // An entry without a port covers the default ones only
        const own =
            addresses.has(`${url.hostname}:${port}`) ||
            (!url.port && addresses.has(url.hostname))
        return own
            ? `${location.origin}${url.pathname}${url.search}${url.hash}`
            : null
    }

    // A page that asks for itself before the user has done anything insists on
    // its own address: sending it back every time would never end
    function insists(kept: string): boolean {
        return (
            !navigator.userActivation?.hasBeenActive &&
            kept.split('#')[0] === location.href.split('#')[0]
        )
    }

    // Scripts above all, which nothing else here can see
    const navigation = (window as { navigation?: EventTarget }).navigation
    navigation?.addEventListener('navigate', event => {
        const {
            cancelable,
            destination,
            downloadRequest,
            formData,
            navigationType,
        } = event as NavigateLike
        // Starting over would lose a posted form's fields: see `submit` below
        if (!cancelable || formData || downloadRequest !== null) {
            return
        }
        const kept = onWarpgate(destination.url)
        if (!kept || insists(kept)) {
            return
        }
        event.preventDefault()
        // Once the cancelled navigation is over
        setTimeout(() => {
            if (navigationType === 'replace') {
                location.replace(kept)
            } else {
                location.assign(kept)
            }
        })
    })

    // Links are changed as they are used, so that one opening a new tab, by
    // click or from its menu, goes to Warpgate too
    function changeLink(event: Event) {
        const link =
            event.target instanceof Element
                ? event.target.closest<HTMLAnchorElement>('a[href], area[href]')
                : null
        const kept = link && onWarpgate(link.href)
        if (link && kept) {
            link.href = kept
        }
    }
    for (const type of ['click', 'auxclick', 'contextmenu']) {
        window.addEventListener(type, changeLink, true)
    }

    window.addEventListener(
        'submit',
        event => {
            // Read as attributes: a field named "action" hides the property
            const form = event.target as Element
            const button = (event as SubmitEvent).submitter
            for (const [element, name] of [
                [form, 'action'],
                [button, 'formaction'],
            ] as const) {
                const value = element?.getAttribute(name)
                const kept = value ? onWarpgate(value) : null
                if (element && kept) {
                    element.setAttribute(name, kept)
                }
            }
        },
        true,
    )

    const open = window.open.bind(window)
    window.open = (url, target, features) =>
        open(url && (onWarpgate(url) ?? url), target, features)
}
