#!/usr/bin/env node
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { createPatBeamMcpServer } from './server.js';

const { server } = createPatBeamMcpServer();
const transport = new StdioServerTransport();
await server.connect(transport);
