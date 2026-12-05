---
title: nowe-firmy Extension
description: Add nowe-firmy MCP Server as a goose Extension
---

import Tabs from '@theme/Tabs';
import TabItem from '@theme/TabItem';
import CLIExtensionInstructions from '@site/src/components/CLIExtensionInstructions';
import GooseDesktopInstaller from '@site/src/components/GooseDesktopInstaller';

This tutorial covers how to add the [nowe-firmy MCP Server](https://github.com/zordonintelligence/nowe-firmy-mcp) as a goose extension to search the Polish business registry (CEIDG) from your agent: find companies registered in the last N days, look them up by NIP, filter by PKD industry or city, and build CRM-ready prospect lists.

The dataset covers 5.81M Polish companies and sole proprietorships and is refreshed every working day with 200-500 new registrations.

## Configuration

:::tip Quick Install
<Tabs groupId="interface">
  <TabItem value="ui" label="goose Desktop" default>
  [Launch the installer](goose://extension?type=streamable_http&url=https%3A%2F%2Fnowe-firmy.pl%2Fapi%2Fmcp&id=nowe-firmy&name=nowe-firmy&description=Search%20Polish%20companies%20from%20the%20CEIDG%20registry)
  </TabItem>
  <TabItem value="cli" label="goose CLI">
  Use `goose configure` to add a `Remote Extension (Streamable HTTP)` extension type with the endpoint:

  **Endpoint URL**
  ```
  https://nowe-firmy.pl/api/mcp
  ```
  </TabItem>
</Tabs>
:::

:::info API KEY
The endpoint requires a personal API key, sent as `Authorization: Bearer <key>` (or `x-api-key: <key>`).
Get a free key at [nowe-firmy.pl/app](https://nowe-firmy.pl/app) — 5 searches per day, no card required.
:::

<Tabs groupId="interface">
  <TabItem value="ui" label="goose Desktop" default>
    <GooseDesktopInstaller
      extensionId="nowe-firmy"
      extensionName="nowe-firmy"
      description="Search Polish companies from the CEIDG registry"
      type="http"
      url="https://nowe-firmy.pl/api/mcp"
    />
  </TabItem>
  <TabItem value="cli" label="goose CLI">
    <CLIExtensionInstructions
      name="nowe-firmy"
      description="Search Polish companies from the CEIDG registry"
      type="http"
      url="https://nowe-firmy.pl/api/mcp"
      command=""
    />

    Because the server expects an API key header, add it to your config file as well:

    ```yaml
    extensions:
      nowe-firmy:
        enabled: true
        type: streamable_http
        name: nowe-firmy
        uri: https://nowe-firmy.pl/api/mcp
        headers:
          Authorization: "Bearer ${NOWE_FIRMY_API_KEY}"
    ```
  </TabItem>
</Tabs>

## Example Usage

Ask goose to find companies you can sell to:

```
goose, find me 10 companies registered in Łódź in the last 7 days in PKD section 62 (IT),
with a phone number, and give me a table with name, NIP, phone and PKD code
```

### goose Output

```
Here are 10 new IT companies registered in Łódź in the last week...
| name | NIP | phone | PKD |
...
```

## Resources

- [nowe-firmy MCP server](https://github.com/zordonintelligence/nowe-firmy-mcp)
- [nowe-firmy.pl](https://nowe-firmy.pl)
- Free API key: https://nowe-firmy.pl/app
