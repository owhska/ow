# ow

Editor de texto escrito em Rust, inspirado no Emacs e no Vim. Combina edição modal, comandos do Emacs e ferramentas integradas para código e projetos.

## Instalação

Instale Rust e Cargo pelo [rustup](https://rustup.rs/), clone o repositório e compile:

```bash
git clone https://github.com/owhska/ow.git ~/ow
cd ~/ow
cargo build --release
```

O executável ficará em `~/ow/target/release/ow`. Para chamá-lo como `ow`, adicione ao `~/.bashrc` ou `~/.zshrc`:

```bash
alias ow="$HOME/ow/target/release/ow"
```

Recarregue o shell (`source ~/.bashrc` ou `source ~/.zshrc`). Abra o editor ou um arquivo:

```bash
ow
ow arquivo.rs
```

Comandos Rust úteis:

```bash
cargo run                  # executar durante o desenvolvimento
cargo run -- arquivo.rs    # executar e abrir um arquivo
cargo check                # verificar compilação
cargo test                 # executar testes
cargo fmt                  # formatar o código
```

## Edição

O modo Vim controla navegação e edição modal; os comandos Emacs oferecem busca, buffers, arquivos, janelas e execução de comandos. Use `C-h b` no editor para consultar e aprender os atalhos disponíveis.

| Teclas | Ação |
|---|---|
| `h/j/k/l`, `w/b/e`, `gg/G` | Navegação Vim |
| `i/a/o`, `ESC` | Entrar/sair do modo Insert |
| `v`, `V`, `C-v` | Seleção por caractere, linha ou bloco |
| `d/c/y` + movimento | Apagar, alterar ou copiar |
| `u`, `C-r`, `.` | Desfazer, refazer e repetir edição |
| `C-s`, `C-r`, `M-%` | Buscar e substituir |
| `C-x C-f`, `C-x C-s`, `C-x b` | Abrir, salvar e trocar arquivo/buffer |
| `C-x 2`, `C-x 3`, `C-x o` | Dividir e alternar janelas |
| `M-x` | Executar comando por nome |
| `SPC` | Atalhos para projeto, buffers, janelas e Git |

No modo Insert, `TAB` / `S-TAB` percorrem sugestões locais ou indentam o código; `RET` insere uma linha. O editor também oferece indentação automática, pareamento de delimitadores, clipboard e suporte a CRLF.

## Sugestões de código com IA

O autocomplete local funciona sem configuração. AI inline completion é opcional e vem desativado; depois de configurá-la, ative com `M-x toggle-ai-completion`. Sugestões aparecem no texto e `M-a` as aceita.

Crie `~/.config/ow/ow.json` com um provedor compatível com a API de chat da OpenAI:

```json
{
  "provider": {
    "meu-provedor": {
      "npm": "@ai-sdk/openai-compatible",
      "name": "Meu provedor",
      "options": {
        "baseURL": "https://api.example.com/v1",
        "caCert": "/absolute/path/to/custom-ca.pem"
      },
      "models": {
        "meu-modelo": {
          "name": "Meu modelo"
        }
      }
    }
  }
}
```

Substitua os valores de exemplo. `caCert` é opcional; use-o para indicar o caminho de um certificado CA personalizado. No editor, execute `M-x ai-select-provider`, `M-x ai-select-model` e `M-x ai-set-api-key`; a chave é armazenada separadamente. O provedor deve aceitar requisições em `/chat/completions`.

As opções booleanas do editor também ficam nesse arquivo:

```json
{
  "editor": {
    "theme": "solar",
    "lineNumbers": true,
    "relativeLineNumbers": false,
    "formatOnSave": false,
    "lspEnabled": true
  }
}
```

Mescle esse objeto com as outras configurações de `ow.json`; os comandos `M-x` atualizam as opções. Arquivos com listas, como bookmarks e histórico, continuam separados. Preferências antigas em arquivos `true`/`false` são migradas automaticamente.

## SQL via MCP

Adicione a configuração `mcp` ao mesmo `ow.json`:

```json
{
  "mcp": {
    "meu-banco": {
      "type": "local",
      "command": [
        "npx",
        "-y",
        "@modelcontextprotocol/server-postgres",
        "postgresql://USUARIO:SENHA@HOST:5432/BANCO"
      ],
      "enabled": true
    }
  }
}
```

O exemplo requer Node.js/npm. Execute `M-x sql-command` e escolha o banco. `M-RET` executa a consulta sob o cursor ou a seleção; `C-c C-r` é uma alternativa. `M-x sql-refresh-schema` atualiza tabelas e `M-x sql-stop` cancela a consulta.

A URL contém credenciais: proteja o arquivo com `chmod 600 ~/.config/ow/ow.json` e configure apenas servidores confiáveis.

## Git, projeto e arquivos

As operações Git usam libgit2 integrado.

| Teclas | Ação |
|---|---|
| `C-x g` ou `SPC g s` | Status |
| `SPC g d`, `SPC g D` | Diff do arquivo ou repositório |
| `SPC g a`, `SPC g u` | Stage / unstage |
| `SPC g c`, `SPC g A` | Commit / amend |
| `SPC g l`, `SPC g b` | Log / blame |
| `SPC g F`, `SPC g P` | Pull / push |
| `SPC f`, `C-x p f` | Buscar arquivo no projeto |
| `SPC p g`, `C-x p g` | Buscar texto no projeto |
| `SPC e`, `C-x d` | Abrir explorador de arquivos |
| `SPC t` | Abrir terminal integrado |

No explorador, `j/k` navegam, `Enter` abre, `c/x/p` copiam/recortam/colam, `r` renomeia e `d` exclui.

## Outras ferramentas

- **LSP:** `M-x lsp` ativa ou desativa o suporte globalmente e troca o servidor conforme o tipo de arquivo atual; `M-x lsp-servers` instala e gerencia servidores. `gd` vai à definição, `K` mostra documentação e `SPC v d` exibe diagnósticos.
- **Realce e temas:** suporte a dezenas de linguagens. `M-x set-theme` seleciona temas como `ow`, `solar`, `ska`, `github-dark`, `basic` e `reverse`; o tema fica salvo em `ow.json` e `OW_THEME` pode sobrescrevê-lo.
- **Formatação:** `M-x toggle-format-on-save` ativa a formatação ao salvar. Configure formatadores em `~/.config/ow/formater`, por exemplo `rust = rustfmt`.
- **HTTP:** `M-x http-command` abre um buffer de requisição; `M-RET` ou `M-x http-send` envia. Use `M-x http-set-token` para definir um token Bearer.

## Testes

```bash
cargo test
```
