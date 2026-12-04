export function clientAccessExamples(origin: string) {
  const base = origin.replace(/\/+$/, "");
  return {
    claude: {
      auth: "x-api-key: <请求 Key> 或 Authorization: Bearer <请求 Key>",
      env: `ANTHROPIC_API_KEY=<请求 Key>\nANTHROPIC_BASE_URL=${base}/cc`,
      curl: `curl '${base}/cc/v1/models' -H 'x-api-key: <请求 Key>'`,
    },
    gemini: {
      auth: "x-goog-api-key: <请求 Key>、?key=<请求 Key> 或 Authorization: Bearer <请求 Key>",
      curl: `curl '${base}/cc/v1beta/models' -H 'x-goog-api-key: <请求 Key>'`,
    },
  };
}
