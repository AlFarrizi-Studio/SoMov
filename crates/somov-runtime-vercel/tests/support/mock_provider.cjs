const http = require('http');

const port = Number(process.env.SOMOV_MOCK_PORT || 18080); // test-only fixed port
const server = http.createServer((request, response) => {
  const url = new URL(request.url, 'http://127.0.0.1');
  console.log(`${request.method} ${url.pathname}`);
  response.setHeader('content-type', 'application/json');

  if (url.pathname === '/health') {
    response.end(JSON.stringify({ status: 'ok' }));
    return;
  }
  if (url.pathname.endsWith('/user/login')) {
    response.end(
      JSON.stringify({
        user_auth_token: 'ci-qobuz-token',
        user: { id: 'user-1' },
      }),
    );
    return;
  }
  if (url.pathname.endsWith('/track/search')) {
    response.end(
      JSON.stringify({
        tracks: {
          items: [
            {
              id: 42,
              title: 'Worker Track',
              version: '',
              performer: { name: 'Worker Artist' },
              album: { title: 'Worker Album' },
              duration: 180,
              isrc: 'USABC2600042',
              streamable: true,
            },
          ],
        },
      }),
    );
    return;
  }
  if (url.pathname.endsWith('/track/getFileUrl')) {
    response.end(
      JSON.stringify({
        url: 'https://cdn.qobuz.com/track.flac',
        format_id: 27,
        mime_type: 'audio/flac',
        bit_depth: 24,
        sampling_rate: 96,
        restrictions: [],
      }),
    );
    return;
  }  if (url.pathname.endsWith('/track/get')) {
    response.end(
      JSON.stringify({
        id: 42,
        title: 'Worker Track',
        version: '',
        performer: { name: 'Worker Artist' },
        album: { title: 'Worker Album' },
        duration: 180,
        isrc: 'USABC2600042',
        streamable: true,
      }),
    );
    return;
  }
  if (url.pathname.endsWith('/searchResults')) {
    response.end(
      JSON.stringify({
        data: [
          {
            type: 'searchResults',
            id: 's1',
            relationships: {
              tracks: {
                data: [{ type: 'tracks', id: '123' }],
                links: {},
              },
            },
          },
        ],
        links: { self: '/searchResults' },
      }),
    );
    return;
  }
  if (url.pathname.endsWith('/tracks/123')) {
    response.end(
      JSON.stringify({
        data: {
          type: 'tracks',
          id: '123',
          attributes: {
            title: 'Midnight Signal',
            version: '',
            duration: 'PT4M2S',
            isrc: 'USABC2600001',
            mediaTags: ['LOSSLESS'],
          },
          relationships: {
            artists: { data: [{ type: 'artists', id: 'a1' }] },
            albums: { data: [{ type: 'albums', id: 'al1' }] },
          },
        },
        included: [
          {
            type: 'artists',
            id: 'a1',
            attributes: { name: 'Example Artist' },
          },
          {
            type: 'albums',
            id: 'al1',
            attributes: { title: 'Night Drive', mediaTags: ['LOSSLESS'] },
            relationships: {
              coverArt: { data: [{ type: 'artworks', id: 'art1' }] },
            },
          },
          {
            type: 'artworks',
            id: 'art1',
            attributes: {
              files: [{ href: 'https://resources.tidal.com/cover.jpg' }],
            },
          },
        ],
      }),
    );
    return;
  }
  if (url.pathname.endsWith('/oauth2/token')) {
    response.end(
      JSON.stringify({
        access_token: 'ci-tidal-token',
        expires_in: 3600,
        token_type: 'Bearer',
        scope: '',
      }),
    );
    return;
  }

  response.statusCode = 404;
  response.end(JSON.stringify({ error: 'not_found', path: url.pathname }));
});

server.listen(port, '127.0.0.1', () => {
  console.log(`mock provider listening on ${port}`);
});

