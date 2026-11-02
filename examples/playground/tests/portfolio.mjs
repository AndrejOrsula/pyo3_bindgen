// The pages link the portfolio's favicon, the one asset they fetch from another site.
// Chrome loads it, so an offline or briefly disconnected runner would report a failed
// request and a console error against a page that has no defect. Tests serve it locally.
const PORTFOLIO_FAVICON = 'https://andrejorsula.github.io/img/favicon.svg';
const FAVICON = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>';

export async function newPageContext(browser, options) {
  const context = await browser.newContext(options);
  await context.route(PORTFOLIO_FAVICON, (route) => route.fulfill({ contentType: 'image/svg+xml', body: FAVICON }));
  return context;
}

// Tries two things the pages' content security policy must refuse, an injected inline
// script and a fetch from another origin, and returns whether the script ran and which
// directives reported a violation. The fetch fails either way; only a policy reports it.
export async function probeContentSecurityPolicy(page) {
  return page.evaluate(async () => {
    const violations = [];
    document.addEventListener('securitypolicyviolation', (event) => violations.push(event.effectiveDirective));
    window.contentSecurityProbeRan = false;
    const script = document.createElement('script');
    script.textContent = 'window.contentSecurityProbeRan = true;';
    document.head.append(script);
    await fetch('https://content-security-probe.invalid/').catch(() => {});
    await new Promise((resolve) => setTimeout(resolve, 200));
    return { inlineScriptRan: window.contentSecurityProbeRan, violations: violations.sort() };
  });
}

// The console errors a browser prints for the refusals that probe provokes.
export const CONTENT_SECURITY_REFUSAL = /Content[- ]Security[- ]Policy/i;
