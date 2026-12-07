---
sidebar_position: 90
title: Desktop Extension Link Allowlist
sidebar_label: Extension Link Allowlist
---

goose Desktop contains a launch-time policy hook for extension installation requests from `goose://` links. When configured, it blocks requests whose commands do not match an approved command prefix.

:::warning Scope
This is not a general extension allowlist or an in-app setting. It applies only to installation links opened in Desktop. It does not apply to the CLI, recipes, schedules, extensions in `config.yaml`, `--with-extension`, or extensions that are already installed.
:::

:::warning Deployment limitation
The packaged Desktop app does not provide a built-in way to set this policy. `GOOSE_ALLOWLIST` must be present in the Desktop process environment when the app starts. Shell startup files such as `.zshrc` and `.bashrc` do not configure apps opened from Finder, the Dock, the Start menu, or a Linux application launcher.

Use this hook only if you control how the Desktop process is launched, such as with a managed launcher or custom packaging. Setting the variable in a terminal does not protect Desktop instances started elsewhere.
:::

## How It Works

1. The allowlist is a YAML file that contains allowed extension command prefixes.
2. If `GOOSE_ALLOWLIST` is present in the Desktop process environment, Desktop fetches the file from that URL when it handles an extension installation link.
3. Desktop compares the requested command with the listed prefixes.
4. If the command does not start with a listed value, Desktop blocks the installation request.

## Configuration

### 1. Create and Deploy Allowlist

The allowlist must be a YAML file with the following structure:

```yaml
extensions:
  - id: extension-id-1
    command: command-name-1
  - id: extension-id-2
    command: command-name-2
  # ... more extensions
```

#### Example

In this example, Desktop accepts installation links whose commands start with one of these values:

```yaml
extensions:
  - id: slack
    command: uvx mcp_slack
  - id: github
    command: uvx mcp_github
  - id: jira
    command: uvx mcp_jira
```


After creating the allowlist, you must deploy it to a URL.


### 2. Configure the Desktop Process

Configure your launcher or package so the goose Desktop process starts with `GOOSE_ALLOWLIST` set to the URL of your YAML file. The exact setup is platform- and deployment-specific. goose does not expose this value in Desktop settings or configure the operating system's application launcher to supply it.

:::info
If this environment variable is not set, Desktop uses its normal extension installation confirmation.
:::


## Best Practices

Allowlist entries use prefix matching. Keep each prefix as specific as possible:

1. **Include expected arguments**: An entry such as `npx` allows every requested command that starts with `npx`. Include the package and arguments needed by the extension.
2. **Include full paths**: To accept a command only from a specific path, include the full path in the allowlist.
3. **Audit regularly**: Review your allowlist frequently to ensure it only contains the commands you intend to allow.
4. **Use HTTPS**: Use an HTTPS URL for your allowlist to prevent man-in-the-middle attacks.
5. **Restrict edit access**: Ensure that only authorized users can edit the allowlist.
6. **Validate entries**: Carefully review the allowlist to ensure only trusted commands are included.
7. **Monitor installations**: Watch for rejected commands during extension installation, which might indicate attempted abuse.


## Troubleshooting

If extensions are being rejected unexpectedly:

1. Confirm that `GOOSE_ALLOWLIST` is present in the environment of the running Desktop process, not only in an interactive shell.
2. Verify that the allowlist file is accessible from the server.
3. Ensure the allowlist file is properly formatted YAML.
4. Check [Desktop logs](/docs/guides/logs) for errors related to fetching or parsing the allowlist.
5. Verify that the command in the installation link starts with a value in the allowlist.
