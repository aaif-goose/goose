---
title: OpenClips.ai Extension
description: Add OpenClips.ai (by Coinis) as a goose Extension for multi-model AI video, image, audio, and ad generation
---

import Tabs from '@theme/Tabs';
import TabItem from '@theme/TabItem';
import CLIExtensionInstructions from '@site/src/components/CLIExtensionInstructions';
import GooseDesktopInstaller from '@site/src/components/GooseDesktopInstaller';

This tutorial covers how to add [OpenClips.ai (by Coinis)](https://openclips.ai/mcp/) as a goose extension so goose can generate videos, images, voice, music, and product ads across multiple AI models with upfront Credit quotes before every paid render.

:::tip Quick Install
<Tabs groupId="interface">
  <TabItem value="ui" label="goose Desktop" default>
    [Launch the installer](goose://extension?type=streamable_http&url=https%3A%2F%2Fmcp.openclips.ai&id=openclips&name=OpenClips.ai&description=Multi-model%20AI%20video%2C%20image%2C%20audio%2C%20and%20ad%20generation%20with%20upfront%20Credit%20quotes)
  </TabItem>
  <TabItem value="cli" label="goose CLI">
    Use `goose configure` to add a `Remote Extension (Streamable HTTP)` extension type with:

    **Endpoint URL**
    ```
    https://mcp.openclips.ai
    ```
  </TabItem>
</Tabs>
:::

## What is OpenClips.ai?

[OpenClips.ai (by Coinis)](https://openclips.ai/skills/) gives builders and marketing teams one shared Credit wallet for launch-ready video ads, images, audio, and multi-model AI generation.

The hosted remote MCP server (`https://mcp.openclips.ai`) uses standard MCP OAuth 2.1 with dynamic client registration (no API key required). Every billable generation shows an exact upfront Credit quote before rendering (`free to try` with ⚡30 Credits on signup; live catalog and rates at [openclips.ai/pricing.md](https://openclips.ai/pricing.md)). For local workflows, companion MIT open-source Agent Skills and a 9-tool local engine (`openclips-core`) live at [github.com/openclips/skills](https://github.com/openclips/skills).

## Configuration

<Tabs groupId="interface">
  <TabItem value="ui" label="goose Desktop" default>
    <GooseDesktopInstaller
      extensionId="openclips"
      extensionName="OpenClips.ai"
      description="Multi-model AI video, image, audio, and ad generation with upfront Credit quotes"
      type="http"
      url="https://mcp.openclips.ai"
    />
  </TabItem>
  <TabItem value="cli" label="goose CLI">
    <CLIExtensionInstructions
      name="OpenClips.ai"
      description="Multi-model AI video, image, audio, and ad generation with upfront Credit quotes"
      type="http"
      url="https://mcp.openclips.ai"
    />
  </TabItem>
</Tabs>

## Example Usage

Once OpenClips.ai is connected and OAuth sign-in completes in your browser, you can ask goose to browse live models, inspect Credit quotes, and generate creatives:

**Inspect live models and rates**
```
List the best OpenClips video models for a 10-second 9:16 product ad and show the exact Credit quote before generating.
```

**Generate a product video concept**
```
Create a 9:16 product hero shot for our stainless-steel bottle and quote the Credit cost for animating it into a 5-second clip.
```

## Resources

- Website & Skills Hub: [openclips.ai/skills/](https://openclips.ai/skills/)
- Hosted MCP Docs: [openclips.ai/mcp/](https://openclips.ai/mcp/)
- Agent Setup Prompt: [openclips.ai/agent-setup/prompt.md](https://openclips.ai/agent-setup/prompt.md)
- Live Pricing: [openclips.ai/pricing.md](https://openclips.ai/pricing.md)
- Source (MIT): [github.com/openclips/skills](https://github.com/openclips/skills)
