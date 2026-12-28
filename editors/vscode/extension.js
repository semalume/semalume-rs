'use strict'

const fs = require('fs')
const { workspace } = require('vscode')
const {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  TransportKind,
} = require('vscode-languageclient/node')

let client = null

function manifestSelector(manifestPath) {
  try {
    const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
    const extensions = new Set()
    for (const language of manifest.languages || []) {
      for (const extension of language.extensions || []) {
        const normalized = String(extension).replace(/^\./, '').trim()
        if (normalized) extensions.add(normalized)
      }
      for (const filename of language.filenames || []) {
        const match = /^\*\.(.+)$/.exec(String(filename))
        if (match) extensions.add(match[1])
      }
    }
    if (extensions.size > 0) {
      return [{ scheme: 'file', pattern: `**/*.{${[...extensions].sort().join(',')}}` }]
    }
  } catch (_error) {
    // Fall back to all files; the server validates the manifest at startup.
  }
  return [{ scheme: 'file' }]
}

async function activate() {
  const config = workspace.getConfiguration('semalume')
  const serverPath = config.get('serverPath') || 'semalume-rs'
  const manifestPath = config.get('workspaceManifestPath')
  let serverOptions
  let documentSelector
  if (manifestPath) {
    serverOptions = new ServerOptions(
      serverPath,
      ['lsp', '--workspace', manifestPath],
      TransportKind.stdio
    )
    documentSelector = manifestSelector(manifestPath)
  } else {
    const grammar = config.get('grammarPath')
    const classification = config.get('classificationPath')
    if (!grammar || !classification) return
    serverOptions = new ServerOptions(
      serverPath,
      ['lsp', '--grammar', grammar, '--classification', classification],
      TransportKind.stdio
    )
    documentSelector = [
      { scheme: 'file', language: config.get('languageId') || 'semalume' },
    ]
  }

  const clientOptions = new LanguageClientOptions({ documentSelector })
  if (manifestPath) {
    const pattern = documentSelector[0] && documentSelector[0].pattern
    clientOptions.synchronize = {
      fileEvents: workspace.createFileSystemWatcher(pattern || '**/*'),
    }
  }
  client = new LanguageClient('semalume', 'Semalume', serverOptions, clientOptions)
  await client.start()
}

function deactivate() {
  return client ? client.stop() : undefined
}

module.exports = { activate, deactivate }
