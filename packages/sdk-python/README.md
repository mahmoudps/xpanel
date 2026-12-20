# xpanel-sdk

Python client of the xPanel (`account`), xWHM (`server`) and xMail (`mailbox`) APIs. Standard library only.

```python
from xpanel_sdk import Client, XpanelApiError

api = Client("server", "https://panel.example.com:2087", token)
accounts = api.call("accounts.list")
one = api.call("accounts.get", path={"id": "alice"})
for page in api.pages("audit.get", query={"limit": 100}):
    print(page)
api.call("accounts.create", body={...}, idempotency_key="order-1042")
```

Operation ids are the ones of the OpenAPI documents in `packages/sdk/openapi`. `xpanel_sdk/operations.json` is written by
`pnpm --filter @xpanel/sdk generate`; do not edit it. Run the tests with
`python3 -B -m unittest discover -s packages/sdk-python`.
