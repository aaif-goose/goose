---
title: Kling AI Extension
description: Add Kling AI Official Remote MCP (Global & China Mainland) as a goose Extension for AI video, image, and audio generation
---

import Tabs from '@theme/Tabs';
import TabItem from '@theme/TabItem';
import GooseDesktopInstaller from '@site/src/components/GooseDesktopInstaller';
import CLIExtensionInstructions from '@site/src/components/CLIExtensionInstructions';

This tutorial covers how to add the official [Kling AI Remote MCP Server](https://kling.ai/app/mcp/guide) (Global and China Mainland) as a goose extension to generate and edit AI videos, images, synchronized audio, and reusable Elements using OAuth 2.1 with zero static API keys.

:::info
Global (`https://kling.ai/mcp/plugin`) and China Mainland (`https://klingai.com/mcp/plugin`) accounts, credits, assets, and tasks are separate. Connect the endpoint matching your Kling AI account region.
:::

:::tip Quick Install
<Tabs groupId="interface">
  <TabItem value="ui-global" label="goose Desktop (Global)" default>
    [Launch the Global installer](goose://extension?type=streamable_http&url=https%3A%2F%2Fkling.ai%2Fmcp%2Fplugin&id=kling-ai&name=Kling%20AI&description=Generate%20AI%20videos%2C%20images%2C%20and%20audio%20with%20Kling%20AI%20Global%20Remote%20MCP)
  </TabItem>
  <TabItem value="ui-cn" label="goose Desktop (China Mainland)">
    [Launch the China Mainland installer](goose://extension?type=streamable_http&url=https%3A%2F%2Fklingai.com%2Fmcp%2Fplugin&id=kling-ai-cn&name=Kling%20AI%20China&description=Generate%20AI%20videos%2C%20images%2C%20and%20audio%20with%20Kling%20AI%20China%20Mainland%20Remote%20MCP)
  </TabItem>
  <TabItem value="cli" label="goose CLI">
    Use `goose configure` to add a `Remote Extension (Streamable HTTP)` extension with either endpoint URL:

    - **Global (`kling.ai`)**: `https://kling.ai/mcp/plugin`
    - **China Mainland (`klingai.com`)**: `https://klingai.com/mcp/plugin`
  </TabItem>
</Tabs>
:::

## Configuration

<Tabs groupId="interface">
  <TabItem value="ui-global" label="goose Desktop (Global)" default>
    <GooseDesktopInstaller
      extensionId="kling-ai"
      extensionName="Kling AI"
      description="Generate AI videos (Kling 4.5 Preview), images (Image 4.0), and audio (Audio 1.0) with Kling AI Global"
      type="http"
      url="https://kling.ai/mcp/plugin"
    />
  </TabItem>
  <TabItem value="ui-cn" label="goose Desktop (China Mainland)">
    <GooseDesktopInstaller
      extensionId="kling-ai-cn"
      extensionName="Kling AI (China Mainland)"
      description="Generate AI videos (Kling 4.5 Preview), images (Image 4.0), and audio (Audio 1.0) with Kling AI China Mainland"
      type="http"
      url="https://klingai.com/mcp/plugin"
    />
  </TabItem>
  <TabItem value="cli-global" label="goose CLI (Global)">
    <CLIExtensionInstructions
      name="Kling AI"
      description="Generate AI videos, images, and audio with Kling AI Global"
      type="http"
      url="https://kling.ai/mcp/plugin"
      timeout={300}
    />
  </TabItem>
  <TabItem value="cli-cn" label="goose CLI (China Mainland)">
    <CLIExtensionInstructions
      name="Kling AI (China Mainland)"
      description="Generate AI videos, images, and audio with Kling AI China Mainland"
      type="http"
      url="https://klingai.com/mcp/plugin"
      timeout={300}
    />
  </TabItem>
</Tabs>

## Authentication

The first time goose connects to the extension, it opens your browser for OAuth 2.1 PKCE sign-in with your Kling AI account (Dynamic Client Registration, no manual API key or client secret required).

- **Global Guide:** https://kling.ai/app/mcp/guide
- **China Mainland Guide:** https://klingai.com/app/mcp/guide

## Available Capabilities

- **Video Generation:** `text_to_video`, `image_to_video`, `omni_ref_video`, `motion_control`, and `draft_to_final_video` (supporting **Kling 4.5 Preview** `kling-video-v4_5_preview`, Kling 4.0, and Kling 4.0 Flash).
- **Image Generation:** `text_to_image` and `image_to_image` (Kling Image 4.0).
- **Audio Generation:** `text_to_audio`, `audio_edit`, and voice management (Kling Audio 1.0).
- **Account & Task Management:** `who_am_i`, `query_membership_and_credits`, `query_tasks`, `element_*`, `file_upload`, and `skill_catalog`.

## Example Usage

### goose Prompt
```
Call who_am_i to verify my connected Kling AI account and available models, then help me craft a 10s Kling 4.5 Preview video prompt before generating anything.
```
