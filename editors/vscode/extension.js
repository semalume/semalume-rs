'use strict'

const { workspace } = require('vscode')
const {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  TransportKind,
} = require('vscode-languageclient/node')

let client = null

async function activate() {
  const config = workspace.getConfiguration('semalume')
  const grammar = config.get('grammarPath')
  const classification = config.get('classificationPath')
  if (!grammar || !classification) return

  const serverOptions = new ServerOptions(
    config.get('serverPath') || 'semalume-rs',
    ['lsp', '--grammar', grammar, '--classification', classification],
    TransportKind.stdio
  )
  const clientOptions = new LanguageClientOptions({
    documentSelector: [
      { scheme: 'file', language: config.get('languageId') || 'semalume' },
    ],
  })
  client = new LanguageClient('semalume', 'Semalume', serverOptions, clientOptions)
  await client.start()
}

function deactivate() {
  return client ? client.stop() : undefined
}

module.exports = { activate, deactivate }
