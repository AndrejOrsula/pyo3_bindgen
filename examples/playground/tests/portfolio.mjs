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
