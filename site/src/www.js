// www.getglide.dev has no pages of its own.
export default {
  fetch(request) {
    const { pathname, search } = new URL(request.url);
    return new Response(null, {
      status: 301,
      headers: { Location: `https://getglide.dev${pathname}${search}`, 'Cache-Control': 'public, max-age=3600', 'Strict-Transport-Security': 'max-age=31536000' },
    });
  },
};
