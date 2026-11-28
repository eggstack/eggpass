# Media translation fixtures

These include documented-shape fixtures for offline translation tests and a sanitized live-probe metadata record; no raw live request or response body is retained. The refusal wire shape is confirmed against the published Responses schema and pinned by `responses-refusal.json` and `responses-stream-refusal.txt`; live provider behaviour is not captured.

`provider_media_probes` holds direct provider measurements taken with `eggpass probe media`: metadata only, never a request or response body. On 2026-11-28 `https://api.x.ai` answered `200 application/json` for `grok-imagine-image-2.0` on `POST /v1/images/generations`, which is why that route is declared. Two x.ai control rows record that an OpenAI-shaped body and an unknown model answer the same `400`, so neither is a model verdict. ChatGPT's subscription token was refused with `401` at the OAuth boundary, so that candidate stays disabled and its endpoint support is unmeasured.

The `disabled_media_routes` row inside `probes` is older and narrower: it records proxy route enablement on 2026-11-27 only, because a candidate that no provider spec declares is refused before any upstream call. It does not describe the current build.

No credential, prompt, response text, or real user media is present. Any image URL and identifier below is synthetic.
