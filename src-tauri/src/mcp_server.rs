use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use axum::{
    Router,
    body::Body,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig,
        ToolAnnotations,
    },
    schemars, tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::browser_tool::BrowserAction;
use crate::desktop_tool::{
    DesktopActionRequest, ScreenRegion, run_computer_use_action_with_abort,
};
use crate::fs_tools::{grep_in_workspace, read_image_asset};
use crate::models::WorkspaceFolder;
use crate::patch::{capture_patch_backups, execute_prepared_patch, prepare_patch};
use crate::security::{
    ApprovalWaitResult, PolicyDecision, RiskLevel, active_workspace, classify_command,
    classify_command_for_shell, decide_browser_policy_with_mcp_port, decide_command_policy,
    decide_computer_use_policy, decide_patch_policy, decide_read_policy, decide_roblox_policy,
    is_sensitive_path, is_valid_http_url, redact_secrets_in_text,
    resolve_in_workspaces,
};
use crate::state::AppCore;

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ExecCommandParams {
    #[schemars(description = "Comando shell para executar no Windows (PowerShell por padrao; use shell='cmd' para comandos simples ~5x mais rapido).")]
    pub cmd: String,
    #[schemars(description = "Resumo curto opcional do comando para exibir na timeline (ex: 'Executar testes').")]
    pub description: Option<String>,
    #[schemars(description = "Diretorio de trabalho dentro de uma pasta autorizada. Omita para usar a pasta ativa.")]
    pub workdir: Option<String>,
    #[schemars(description = "Se true, aloca ConPTY interativo; se false ou omitido, usa pipes.")]
    pub tty: Option<bool>,
    #[schemars(description = "Tempo maximo de espera em ms antes de retornar session_id (padrao 10000).")]
    pub yield_time_ms: Option<u64>,
    #[schemars(description = "Shell opcional: powershell (padrao), pwsh ou cmd.")]
    pub shell: Option<String>,
    #[schemars(description = "Limite aproximado de tokens na saida (padrao 8000).")]
    pub max_output_tokens: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WriteStdinParams {
    #[schemars(description = "Identificador da sessao retornado por exec_command.")]
    pub session_id: u64,
    #[schemars(description = "Texto/bytes a enviar para stdin (inclua \\n para Enter). Omita ou passe vazio apenas para ler nova saida.")]
    pub chars: Option<String>,
    #[schemars(description = "Tempo de espera em ms pela saida (padrao 1500).")]
    pub yield_time_ms: Option<u64>,
    #[schemars(description = "Limite aproximado de tokens na saida (padrao 8000).")]
    pub max_output_tokens: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ApplyPatchParams {
    #[schemars(description = "Patch completo entre '*** Begin Patch' e '*** End Patch' (Add File, Update File, Delete File, Move to).")]
    pub input: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ReadFileParams {
    #[serde(default)]
    #[schemars(description = "Caminho relativo a pasta ativa ou caminho absoluto autorizado (opcional se usar paths).")]
    pub path: Option<String>,
    #[serde(default)]
    #[schemars(description = "Lista opcional de arquivos para ler em lote em 1 chamada (suporta fatias por arquivo no formato 'caminho:inicio-fim', ex: ['src/a.rs:1-40', 'src/b.rs:50-90']).")]
    pub paths: Option<Vec<String>>,
    #[schemars(description = "Linha inicial (base 1).")]
    pub start_line: Option<usize>,
    #[schemars(description = "Linha final (base 1, inclusiva).")]
    pub end_line: Option<usize>,
    #[schemars(description = "Limite de bytes de retorno (padrao 65536).")]
    pub max_bytes: Option<usize>,
    #[schemars(description = "Se true, ignora o aviso de deduplicacao da sessao e retorna o conteudo completo novamente.")]
    pub force: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ViewImageParams {
    #[schemars(description = "Caminho relativo a pasta ativa ou caminho absoluto autorizado da imagem (.png, .jpg, .jpeg, .webp, .gif).")]
    pub path: String,
    #[schemars(description = "Limite de bytes de leitura da imagem (padrao 5242880, maximo 10485760).")]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ListDirParams {
    #[schemars(description = "Diretorio alvo (omita para listar a pasta ativa).")]
    pub path: Option<String>,
    #[schemars(description = "Profundidade maxima (1 a 5, padrao 2).")]
    pub depth: Option<usize>,
    #[schemars(description = "Deslocamento inicial (base 0) para paginacao.")]
    #[serde(default)]
    pub offset: Option<usize>,
    #[schemars(description = "Maximo de entradas retornadas (padrao 200).")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct GrepFilesParams {
    #[schemars(description = "Padrao regex para buscar no conteudo dos arquivos.")]
    pub pattern: String,
    #[schemars(description = "Diretorio raiz da busca (omita para usar a pasta ativa).")]
    pub path: Option<String>,
    #[schemars(description = "Filtro glob opcional (ex: *.rs, *.ts).")]
    pub glob: Option<String>,
    #[schemars(description = "Ignorar maiusculas/minusculas (padrao false).")]
    pub case_insensitive: Option<bool>,
    #[schemars(description = "Se true, agrupa por arquivo retornando apenas caminhos + contagem de ocorrencias.")]
    #[serde(default)]
    pub files_only: Option<bool>,
    #[schemars(description = "Deslocamento inicial (base 0) para paginacao.")]
    #[serde(default)]
    pub offset: Option<usize>,
    #[schemars(description = "Maximo de linhas/arquivos retornados (padrao 100).")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FindFilesParams {
    #[schemars(description = "Padrao de nome ou glob (ex: *.tsx ou Cargo.toml).")]
    pub pattern: String,
    #[schemars(description = "Diretorio raiz da busca (omita para usar a pasta ativa).")]
    pub path: Option<String>,
    #[schemars(description = "Deslocamento inicial (base 0) para paginacao.")]
    #[serde(default)]
    pub offset: Option<usize>,
    #[schemars(description = "Maximo de arquivos retornados (padrao 150).")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BrowserInspectParams {
    #[schemars(description = "URL para inspecionar via Edge headless (ex: http://127.0.0.1:5173).")]
    pub url: String,
    #[schemars(description = "Aguardo adicional apos carregamento em ms (padrao 450).")]
    pub wait_ms: Option<u64>,
    #[schemars(description = "Largura da viewport em px (padrao 1280).")]
    pub width: Option<u32>,
    #[schemars(description = "Altura da viewport em px (padrao 800).")]
    pub height: Option<u32>,
    #[schemars(description = "Incluir imagem PNG base64 na resposta MCP (padrao true). Se false, pula captura e economiza latencia.")]
    pub include_image: Option<bool>,
    #[schemars(description = "Se true e include_image=false, ainda salva screenshot no servidor local para link compartilhavel.")]
    #[serde(default)]
    pub save_preview: Option<bool>,
    #[schemars(description = "Fator de escala DPI/HiDPI (1.0 a 3.0, padrao 1.0).")]
    #[serde(default)]
    pub device_scale_factor: Option<f64>,
    #[schemars(description = "Se true, captura pagina inteira alem da viewport (captureBeyondViewport).")]
    #[serde(default)]
    pub full_page: Option<bool>,
    #[schemars(description = "Emulacao mobile explicita (padrao: automatico quando width < 640).")]
    #[serde(default)]
    pub mobile: Option<bool>,
    #[schemars(description = "Se true com session_id, reinicia o contexto nomeado antes da inspecao.")]
    #[serde(default)]
    pub reset_session: Option<bool>,
    #[schemars(description = "Lista opcional de acoes sequenciais estilo Playwright executadas antes da captura final (click, fill, type, select, press, wait, wait_for, scroll, navigate, eval).")]
    pub actions: Option<Vec<BrowserAction>>,
    #[schemars(description = "ID/nome opcional de sessao browser para persistir cookies/storage entre chamadas (omita para contexto efemero isolado).")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CheckApprovalParams {
    #[schemars(description = "ID da aprovacao pendente retornado anteriormente.")]
    pub approval_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct StartChatParams {
    #[schemars(description = "Titulo curto (2 a 5 palavras) para listar este chat na sidebar esquerda (ex: 'Pagoda voxel 3D').")]
    pub title: String,
    #[schemars(description = "Descricao/pedido deste turno para aparecer na timeline sem repetir o titulo curto da sidebar (ex: 'Recriar projeto anterior com pagoda voxel, lago e cerejeiras').")]
    pub message: Option<String>,
    #[serde(alias = "chat_id")]
    #[schemars(description = "ID do chat ja existente nesta mesma conversa do ChatGPT Web (para continuar no mesmo chat sem criar entrada duplicada).")]
    pub session_id: Option<i64>,
    #[schemars(description = "Passe true apenas se estiver abrindo uma conversa totalmente nova no ChatGPT Web e precisar forcar um chat separado mesmo dentro da mesma sessao MCP.")]
    pub new_chat: Option<bool>,
    #[schemars(description = "Pasta autorizada associada opcional (omita para usar a pasta ativa).")]
    pub workspace: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct StartTurnParams {
    #[serde(alias = "session_id")]
    #[schemars(description = "ID do chat retornado por start_chat nesta conversa (ou omita para anexar ao ultimo chat ativo/recente desta pasta).")]
    pub chat_id: Option<i64>,
    #[schemars(description = "Resumo claro do novo pedido do usuario neste turno para a timeline (nao repita o titulo do chat).")]
    pub message: String,
    #[schemars(description = "Pasta autorizada associada opcional.")]
    pub workspace: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FinishChatParams {
    #[serde(alias = "chat_id")]
    #[schemars(description = "ID opcional do chat iniciado por start_chat (omita para encerrar o turno ativo atual).")]
    pub session_id: Option<i64>,
    #[schemars(description = "ID opcional do turno especifico a encerrar.")]
    pub turn_id: Option<i64>,
    #[schemars(description = "Resumo final deste turno renderizado em Markdown (suporta titulos ###, listas e sub-listas - / 1., **negrito**, `codigo/arquivo` inline, blocos ``` e tabelas). Escreva um resumo claro e escaneavel (intro curta, secao ### se houver topicos, listas com sub-itens e simbolos/arquivos em crases) em vez de texto corrido.")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ComputerUseActionStep {
    #[schemars(description = "Acao: 'screenshot', 'capture_window', 'list_windows', 'focus_window', 'click', 'double_click', 'right_click', 'move', 'drag', 'scroll', 'type', 'keypress' ou 'wait'.")]
    pub action: String,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub end_x: Option<i32>,
    pub end_y: Option<i32>,
    pub button: Option<String>,
    pub click_count: Option<u32>,
    pub delta_x: Option<i32>,
    pub delta_y: Option<i32>,
    pub text: Option<String>,
    pub keys: Option<Vec<String>>,
    pub window_query: Option<String>,
    pub hwnd: Option<isize>,
    pub region: Option<ScreenRegion>,
    pub wait_ms: Option<u64>,
    pub window_relative: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ComputerUseParams {
    #[schemars(description = "Acao de desktop Windows: 'screenshot', 'capture_window', 'list_windows', 'focus_window', 'click', 'double_click', 'right_click', 'move', 'drag', 'scroll', 'type', 'keypress' ou 'wait'.")]
    pub action: String,
    #[schemars(description = "Coordenada horizontal absoluta na tela virtual (px).")]
    pub x: Option<i32>,
    #[schemars(description = "Coordenada vertical absoluta na tela virtual (px).")]
    pub y: Option<i32>,
    #[schemars(description = "Coordenada X final para acao 'drag'.")]
    pub end_x: Option<i32>,
    #[schemars(description = "Coordenada Y final para acao 'drag'.")]
    pub end_y: Option<i32>,
    #[schemars(description = "Botao do mouse para 'click'/'drag': 'left' (padrao), 'right' ou 'middle'.")]
    pub button: Option<String>,
    #[schemars(description = "Numero de cliques para 'click' (1 a 3, padrao 1).")]
    pub click_count: Option<u32>,
    #[schemars(description = "Rolagem horizontal em notches para 'scroll'.")]
    pub delta_x: Option<i32>,
    #[schemars(description = "Rolagem vertical em notches para 'scroll' (positivo=cima, negativo=baixo, padrao -3).")]
    pub delta_y: Option<i32>,
    #[schemars(description = "Texto Unicode a digitar quando action='type'.")]
    pub text: Option<String>,
    #[schemars(description = "Lista de teclas para combinar/pressionar quando action='keypress' (ex: [\"ctrl\", \"s\"], [\"alt\", \"tab\"], [\"enter\"]), ou modificadores opcionais mantidos pressionados durante 'click'/'double_click'/'right_click'/'drag' (ex: [\"ctrl\"], [\"shift\"], [\"alt\"], [\"win\"]).")]
    pub keys: Option<Vec<String>>,
    #[schemars(description = "Trecho do titulo da janela para 'focus_window' ou captura filtrada em 'screenshot'.")]
    pub window_query: Option<String>,
    #[schemars(description = "Handle HWND opcional da janela obtido via 'list_windows'.")]
    pub hwnd: Option<isize>,
    #[schemars(description = "Regiao opcional {x, y, width, height} para recortar 'screenshot'.")]
    pub region: Option<ScreenRegion>,
    #[schemars(description = "Duracao de espera em ms para action='wait' (50 a 10000, padrao 500).")]
    pub wait_ms: Option<u64>,
    #[schemars(description = "Capturar screenshot atualizada apos a acao (padrao true para acoes interativas).")]
    pub capture_after: Option<bool>,
    #[schemars(description = "Incluir imagem PNG base64 na resposta MCP (padrao true).")]
    pub include_image: Option<bool>,
    #[schemars(description = "Se true, interpreta x, y, end_x e end_y como coordenadas relativas ao canto superior esquerdo da janela alvo (window_query, hwnd ou janela ativa).")]
    pub window_relative: Option<bool>,
    #[schemars(description = "Lote opcional de acoes desktop executadas em sequencia (captura imagem apenas no final se capture_after/include_image=true).")]
    #[serde(default)]
    pub actions: Option<Vec<ComputerUseActionStep>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RobloxListToolsParams {
    #[schemars(description = "Filtro opcional (case-insensitive) por nome ou descricao (ex: 'luau', 'mesh', 'script', 'scene', 'asset').")]
    pub query: Option<String>,
    #[schemars(description = "Nome exato de uma ferramenta Roblox (ex: 'execute_luau', 'generate_scene', 'multi_edit') para retornar seu inputSchema completo.")]
    pub tool_name: Option<String>,
    #[schemars(description = "Se true, recarrega a lista diretamente do StudioMCP.exe ignorando o cache local.")]
    pub refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RobloxCallToolParams {
    #[schemars(description = "Nome exato da ferramenta do Roblox Studio MCP a executar (descubra via roblox_list_tools).")]
    pub tool_name: String,
    #[schemars(description = "Objeto JSON com os argumentos esperados pelo inputSchema da ferramenta Roblox (omita ou passe {} se nao houver parametros).")]
    pub arguments: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DeferredAction {
    ExecCommand {
        params: ExecCommandParams,
        resolved_workdir: String,
    },
    WriteStdin {
        params: WriteStdinParams,
    },
    ApplyPatch {
        params: ApplyPatchParams,
        diff_preview: String,
        #[serde(default)]
        expected_before_hashes: Vec<(String, Option<String>)>,
    },
    ReadFile {
        params: ReadFileParams,
    },
    ViewImage {
        params: ViewImageParams,
    },
    BrowserInspect {
        params: BrowserInspectParams,
    },
    ComputerUse {
        params: ComputerUseParams,
    },
    RobloxCallTool {
        params: RobloxCallToolParams,
    },
    ProcessManage {
        params: ProcessManageParams,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProcessManageParams {
    #[schemars(description = "Acao: 'list', 'status', 'logs', 'kill' ou 'cleanup_orphans'.")]
    pub action: String,
    #[schemars(description = "ID da sessao de processo para status, logs ou kill.")]
    pub session_id: Option<u64>,
    #[schemars(description = "Linha inicial (base 0) para leitura paginada em logs.")]
    pub offset: Option<usize>,
    #[schemars(description = "Quantidade maxima de linhas em logs (padrao 200, max 500).")]
    pub limit: Option<usize>,
    #[schemars(description = "Filtro opcional de workspace para action='list' ou 'cleanup_orphans'.")]
    #[serde(default)]
    pub workspace: Option<String>,
}

pub fn extract_exec_command_from_detail_json(detail_json: &str) -> Option<String> {
    match serde_json::from_str::<DeferredAction>(detail_json).ok()? {
        DeferredAction::ExecCommand { params, .. } => Some(params.cmd),
        _ => None,
    }
}

fn is_apply_patch_shell_attempt(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.contains("*** Begin Patch") && trimmed.contains("*** End Patch") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("apply_patch") {
        return rest.is_empty()
            || rest.starts_with(|c: char| c.is_whitespace() || c == '<' || c == '\'' || c == '"');
    }
    false
}

const MAX_READ_BATCH_PATHS: usize = 50;

fn collect_read_paths(params: &ReadFileParams) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let norm_key = |s: &str| {
        #[cfg(windows)]
        {
            s.replace('\\', "/").to_lowercase()
        }
        #[cfg(not(windows))]
        {
            s.to_string()
        }
    };
    if let Some(single) = params.path.as_deref() {
        let trimmed = single.trim();
        if !trimmed.is_empty() && seen.insert(norm_key(trimmed)) {
            out.push(trimmed.to_string());
        }
    }
    if let Some(list) = &params.paths {
        for item in list {
            if out.len() >= MAX_READ_BATCH_PATHS {
                break;
            }
            let trimmed = item.trim();
            if !trimmed.is_empty() && seen.insert(norm_key(trimmed)) {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

type ReadBatchItem = (String, Option<(std::path::PathBuf, String)>, Option<String>);

fn inspect_read_batch_with_cache(
    cache: &crate::tool_cache::ToolCache,
    workspaces: &[WorkspaceFolder],
    paths: &[String],
) -> anyhow::Result<(Vec<ReadBatchItem>, bool)> {
    let single = paths.len() == 1;
    let mut inspected = Vec::with_capacity(paths.len());
    let mut any_sensitive = false;
    let mut ok_count = 0usize;
    let mut first_err = None;
    for p in paths {
        let (clean_path, _, _) = crate::tool_cache::parse_path_with_line_range(p);
        match cache.inspect_read_metadata(workspaces, &clean_path) {
            Ok((resolved, ws_path, sensitive)) => {
                any_sensitive |= sensitive;
                ok_count += 1;
                inspected.push((p.clone(), Some((resolved, ws_path)), None));
            }
            Err(e) => {
                let msg = e.to_string();
                if single {
                    return Err(anyhow::anyhow!("{msg}"));
                }
                if first_err.is_none() {
                    first_err = Some(msg.clone());
                }
                inspected.push((p.clone(), None, Some(msg)));
            }
        }
    }
    if ok_count == 0 {
        return Err(anyhow::anyhow!(
            "{}",
            first_err.unwrap_or_else(|| "Nenhum arquivo valido para ler.".to_string())
        ));
    }
    Ok((inspected, any_sensitive))
}

fn execute_read_batch_with_cache(
    cache: &crate::tool_cache::ToolCache,
    inspected: &[ReadBatchItem],
    params: &ReadFileParams,
    chat_map: &HashMap<String, i64>,
) -> anyhow::Result<Vec<ContentBlock>> {
    let single = inspected.len() == 1;
    let mut remaining_bytes = params.max_bytes.unwrap_or(65_536).min(262_144);
    let mut chunks = Vec::with_capacity(inspected.len());
    for (idx, (path, ok_opt, err_opt)) in inspected.iter().enumerate() {
        if let Some(err_msg) = err_opt {
            chunks.push(format!("[ERRO em '{path}': {err_msg}]"));
            continue;
        }
        let Some((resolved, ws_path)) = ok_opt else {
            continue;
        };
        if !single && remaining_bytes == 0 {
            let omitted = inspected.len() - idx;
            chunks.push(format!(
                "... [limite de bytes atingido; {omitted} arquivo(s) restante(s) omitido(s)]"
            ));
            break;
        }
        let chat_id = chat_map.get(ws_path).copied();
        let budget = if single {
            params.max_bytes
        } else {
            Some(remaining_bytes)
        };
        let (_, inline_start, inline_end) = crate::tool_cache::parse_path_with_line_range(path);
        let eff_start = inline_start.or(params.start_line);
        let eff_end = inline_end.or(params.end_line);
        match cache.read_file_resolved(
            resolved,
            ws_path,
            eff_start,
            eff_end,
            budget,
            chat_id,
            params.force.unwrap_or(false),
        ) {
            Ok((txt, _, _)) => {
                remaining_bytes = remaining_bytes.saturating_sub(txt.len());
                chunks.push(txt);
            }
            Err(e) if !single => {
                chunks.push(format!("[ERRO em '{path}': {e}]"));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(vec![ContentBlock::text(chunks.join("\n\n"))])
}

#[derive(Default)]
struct McpChatBindings {
    last_chat_id: Option<i64>,
    by_workspace: HashMap<String, i64>,
    redirected_from_chat_to_ws: HashMap<(i64, String), i64>,
    injected_agents_hashes: HashMap<i64, String>,
}

fn ws_binding_key(ws: Option<&str>) -> String {
    ws.map(crate::db::normalize_workspace_key)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "__none__".to_string())
}

fn compact_tool_description(name: &str) -> Option<&'static str> {
    match name {
        "exec_command" => Some("Executa comando Windows (PowerShell/pwsh/cmd) na pasta autorizada."),
        "write_stdin" => Some("Envia stdin ou le saida de sessao de terminal ativa."),
        "apply_patch" => Some("Aplica patch transacional (*** Begin Patch ... *** End Patch) com snapshot automatico."),
        "read_file" => Some("Le arquivo (path) ou lote com fatias (paths: [\"a.rs:1-40\"])."),
        "view_image" => Some("Carrega imagem local do workspace para inspecao visual."),
        "list_dir" => Some("Lista arquivos e subpastas respeitando .gitignore."),
        "grep_files" => Some("Busca regex nos arquivos (combine termos com |)."),
        "find_files" => Some("Localiza arquivos por glob/nome."),
        "browser_inspect" => Some("Inspeciona e interage com URL via Edge headless (warm pool CDP)."),
        "start_chat" => Some("Inicia chat na sidebar (1a mensagem da conversa/pasta) e abre o 1o turno."),
        "start_turn" => Some("Abre novo turno no chat atual na mesma conversa/pasta."),
        "finish_turn" => Some("Finaliza o turno atual com resumo Markdown na timeline."),
        "computer_use" => Some("Automacao de desktop Windows (screenshot, capture_window, janelas, mouse, teclado)."),
        "roblox_list_tools" => Some("Lista ou consulta schemas das tools do Roblox Studio MCP."),
        "roblox_call_tool" => Some("Executa tool oficial do Roblox Studio MCP."),
        "check_approval" => Some("Verifica e executa aprovacao pendente (#approval_id)."),
        "process_manage" => Some("Gerencia processos e logs paginados (list, status, logs, kill, cleanup_orphans)."),
        _ => None,
    }
}

fn compact_param_enum(tool_name: &str, prop_name: &str) -> Option<&'static [&'static str]> {
    match (tool_name, prop_name) {
        (_, "action") => match tool_name {
            "computer_use" => Some(&[
                "screenshot",
                "capture_window",
                "list_windows",
                "focus_window",
                "click",
                "double_click",
                "right_click",
                "move",
                "drag",
                "scroll",
                "type",
                "keypress",
                "wait",
            ]),
            "process_manage" => Some(&["list", "status", "logs", "kill", "cleanup_orphans"]),
            _ => None,
        },
        ("exec_command", "shell") => Some(&["powershell", "pwsh", "cmd"]),
        _ => None,
    }
}

fn compact_param_description(tool_name: &str, prop_name: &str) -> Option<&'static str> {
    match (tool_name, prop_name) {
        (_, "action") => match tool_name {
            "computer_use" => Some("Acao desktop Windows"),
            "process_manage" => Some("Acao sobre processos"),
            _ => None,
        },
        ("exec_command", "shell") => Some("Shell Windows (powershell|pwsh|cmd)"),
        ("read_file", "paths") => Some("Lote com fatia opcional (ex: [\"a.rs:1-40\"])"),
        ("browser_inspect", "actions") => Some("Acoes Playwright: click|fill|type|select|press|wait|wait_for|scroll|navigate|eval"),
        ("browser_inspect", "session_id") => Some("Sessao nomeada para cookies/storage"),
        ("browser_inspect", "include_image") => Some("Incluir PNG base64 (padrao true; false economiza latencia)"),
        ("computer_use", "keys") => Some("Teclas p/ keypress ou modificadores em click/drag"),
        ("computer_use", "window_relative") => Some("Se true, x/y relativos a janela alvo"),
        ("computer_use", "actions") => Some("Lote sequencial de passos desktop"),
        ("grep_files", "files_only") => Some("Retorna apenas caminhos com contagem"),
        ("start_chat", "message") | ("start_turn", "message") => Some("Pedido do usuario neste turno"),
        ("finish_turn", "summary") => Some("Resumo final em Markdown"),
        _ => None,
    }
}

fn compact_schema_node(
    tool_name: &str,
    prop_name: Option<&str>,
    node: &mut serde_json::Map<String, serde_json::Value>,
    defs: &serde_json::Map<String, serde_json::Value>,
) {
    node.remove("$schema");
    node.remove("title");
    node.remove("format");
    if node.get("minimum").and_then(|v| v.as_f64()) == Some(0.0) {
        node.remove("minimum");
    }

    for key in ["anyOf", "oneOf"] {
        let mut extracted_non_null = None;
        if let Some(serde_json::Value::Array(arr)) = node.get(key) {
            if arr.len() == 2 {
                let is_null_0 = arr[0].get("type").and_then(|v| v.as_str()) == Some("null");
                let is_null_1 = arr[1].get("type").and_then(|v| v.as_str()) == Some("null");
                if is_null_0 {
                    extracted_non_null = arr[1].as_object().cloned();
                } else if is_null_1 {
                    extracted_non_null = arr[0].as_object().cloned();
                }
            }
        }
        if let Some(sub) = extracted_non_null {
            node.remove(key);
            for (k, v) in sub {
                node.entry(k).or_insert(v);
            }
        }
    }

    if let Some(ref_str) = node.get("$ref").and_then(|v| v.as_str()).map(str::to_string) {
        node.remove("$ref");
        let def_name = ref_str
            .strip_prefix("#/$defs/")
            .or_else(|| ref_str.strip_prefix("#/definitions/"))
            .unwrap_or(&ref_str);
        if def_name == "BrowserAction" {
            node.insert("type".to_string(), serde_json::json!("object"));
            node.insert("required".to_string(), serde_json::json!(["type"]));
            node.insert(
                "properties".to_string(),
                serde_json::json!({
                    "type": { "type": "string", "enum": ["click", "fill", "type", "select", "press", "wait", "wait_for", "scroll", "navigate", "eval"] },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "value": { "type": "string" },
                    "key": { "type": "string" },
                    "url": { "type": "string" },
                    "script": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "ms": { "type": "integer" },
                    "timeout_ms": { "type": "integer" }
                }),
            );
        } else if let Some(serde_json::Value::Object(def_obj)) = defs.get(def_name) {
            for (k, v) in def_obj {
                node.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    if let Some(serde_json::Value::Array(types)) = node.get("type") {
        let non_null: Vec<&str> = types
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|t| *t != "null")
            .collect();
        if non_null.len() == 1 {
            node.insert(
                "type".to_string(),
                serde_json::Value::String(non_null[0].to_string()),
            );
        }
    }

    if let Some(p_name) = prop_name {
        if let Some(enum_vals) = compact_param_enum(tool_name, p_name) {
            node.insert("enum".to_string(), serde_json::json!(enum_vals));
        }
        match compact_param_description(tool_name, p_name) {
            Some(short_desc) => {
                node.insert(
                    "description".to_string(),
                    serde_json::Value::String(short_desc.to_string()),
                );
            }
            None => {
                node.remove("description");
            }
        }
    } else {
        node.remove("description");
    }

    if let Some(serde_json::Value::Object(props)) = node.get_mut("properties") {
        let keys: Vec<String> = props.keys().cloned().collect();
        for k in keys {
            if let Some(serde_json::Value::Object(child)) = props.get_mut(&k) {
                compact_schema_node(tool_name, Some(&k), child, defs);
            }
        }
    }

    if let Some(serde_json::Value::Object(items)) = node.get_mut("items") {
        compact_schema_node(tool_name, None, items, defs);
    }
}

fn compact_mcp_tool_attr(name: &str, attr: &mut rmcp::model::Tool) {
    if let Some(short) = compact_tool_description(name) {
        attr.description = Some(std::borrow::Cow::Borrowed(short));
    }
    let mut schema = (*attr.input_schema).clone();
    let defs = schema
        .remove("$defs")
        .or_else(|| schema.remove("definitions"))
        .and_then(|v| match v {
            serde_json::Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    compact_schema_node(name, None, &mut schema, &defs);
    attr.input_schema = Arc::new(schema);
}

#[derive(Clone)]
pub struct GptCodeMcpServer {
    core: Arc<AppCore>,
    tool_router: ToolRouter<Self>,
    chat_bindings: Arc<std::sync::Mutex<McpChatBindings>>,
    stdin_buffers: Arc<std::sync::Mutex<HashMap<u64, String>>>,
}

#[tool_router]
impl GptCodeMcpServer {
    pub fn new(core: Arc<AppCore>) -> Self {
        let mut router = Self::tool_router();
        let read_only_names = [
            "read_file",
            "view_image",
            "list_dir",
            "grep_files",
            "find_files",
            "roblox_list_tools",
        ];
        for (name, route) in router.map.iter_mut() {
            let is_ro = read_only_names.contains(&name.as_ref());
            let is_destructive = matches!(
                name.as_ref(),
                "exec_command" | "apply_patch" | "process_manage"
            );
            route.attr.annotations = Some(
                ToolAnnotations::new()
                    .read_only(is_ro)
                    .destructive(is_destructive)
                    .open_world(matches!(name.as_ref(), "browser_inspect" | "computer_use")),
            );
            compact_mcp_tool_attr(name.as_ref(), &mut route.attr);
        }
        Self {
            core,
            tool_router: router,
            chat_bindings: Arc::new(std::sync::Mutex::new(McpChatBindings::default())),
            stdin_buffers: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    #[tool(description = "Executa comandos de terminal Windows (PowerShell, pwsh ou CMD; com ConPTY opcional) em uma pasta autorizada. Regras Windows: use -LiteralPath em PowerShell (Test-Path/Get-Content/Remove-Item), passe -WindowStyle Hidden em Start-Process para helpers em segundo plano, nunca misture enumeracao PowerShell com cmd /c para excluir/mover, e chame a ferramenta nativa apply_patch (nunca via terminal) para editar arquivos. Retorna stdout/stderr ou session_id.")]
    async fn exec_command(
        &self,
        Parameters(params): Parameters<ExecCommandParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        if is_apply_patch_shell_attempt(&params.cmd) {
            return Ok(self.early_tool_err(
                "exec_command",
                started,
                "USE_APPLY_PATCH",
                "Nao execute apply_patch nem patches '*** Begin Patch ... *** End Patch' dentro de exec_command.",
                Some("Chame diretamente a ferramenta nativa `apply_patch` passando o patch em `input`."),
            ));
        }

        let workspaces = match self.core.list_workspaces() {
            Ok(w) => w,
            Err(e) => {
                return Ok(self.early_tool_err(
                    "exec_command",
                    started,
                    "WORKSPACE_ERROR",
                    &format!("Erro ao ler pastas: {e}"),
                    None,
                ))
            }
        };
        let req_preview = serde_json::to_string(&params).unwrap_or_default();
        let (resolved_dir, ws) =
            match resolve_in_workspaces(&workspaces, params.workdir.as_deref(), false) {
                Ok(v) => v,
                Err(e) => {
                    let msg = e.to_string();
                    self.core.diagnostics.record_tool_call(
                        "exec_command",
                        started.elapsed().as_millis() as u64,
                        false,
                        Some(&msg),
                    );
                    let _ = self.core.db.record_audit(
                        "exec_command",
                        params.workdir.as_deref(),
                        &format!("Bloqueado: {}", params.cmd),
                        RiskLevel::High.as_str(),
                        "blocked",
                        "denied",
                        started.elapsed().as_millis() as i64,
                        &req_preview,
                        &msg,
                    );
                    self.core.notify_ui();
                    return Ok(tool_err_structured("WORKSPACE_ACCESS_DENIED", &msg, None));
                }
            };
        if !resolved_dir.is_dir() {
            return Ok(self.early_tool_err(
                "exec_command",
                started,
                "INVALID_WORKDIR",
                &format!("workdir nao e um diretorio: {}", resolved_dir.display()),
                None,
            ));
        }

        let mode = self.core.approval_mode().unwrap_or(crate::models::ApprovalMode::Default);
        let approved_prefixes = self.core.approved_prefixes().unwrap_or_default();
        let risk = classify_command_for_shell(&params.cmd, params.shell.as_deref(), &approved_prefixes);
        let decision = decide_command_policy(mode, risk);
        let summary = params
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|d| format!("Executar comando: {d}"))
            .unwrap_or_else(|| format!("Executar comando: {}", params.cmd));

        if decision == PolicyDecision::RequireApproval {
            let approval_summary = match params.description.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(d) => format!("Executar comando: {d} (`{}`)", crate::db::truncate_chars(&params.cmd, 120)),
                None => format!("Executar comando: {}", crate::db::truncate_chars(&params.cmd, 160)),
            };
            let deferred = DeferredAction::ExecCommand {
                params: params.clone(),
                resolved_workdir: resolved_dir.to_string_lossy().to_string(),
            };
            let detail_json = serde_json::to_string_pretty(&deferred).unwrap_or_default();
            return self
                .gate_and_run(
                    "exec_command",
                    Some(&ws.path),
                    &approval_summary,
                    &detail_json,
                    risk,
                    &req_preview,
                    started,
                    deferred,
                )
                .await;
        }

        let res = self.run_exec_command(&params, &resolved_dir).await;
        self.finish_audited(
            "exec_command",
            Some(&ws.path),
            &summary,
            risk,
            "auto_allow",
            started,
            &req_preview,
            res,
        )
    }

    #[tool(description = "Envia texto/comandos para stdin ou coleta nova saida de uma sessao de terminal ativa pelo session_id.")]
    async fn write_stdin(
        &self,
        Parameters(params): Parameters<WriteStdinParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        if let Err(e) = self.ensure_session_authorized(params.session_id).await {
            return Ok(tool_err(e.to_string()));
        }
        let chars = params.chars.as_deref().unwrap_or("");
        let mode = self.core.approval_mode().unwrap_or(crate::models::ApprovalMode::Default);
        let is_poll_only = chars.is_empty();
        let combined_for_risk = if is_poll_only {
            String::new()
        } else if let Ok(mut map) = self.stdin_buffers.lock() {
            let entry = map.entry(params.session_id).or_default();
            entry.push_str(chars);
            if entry.len() > 4096 {
                let cut = entry.len() - 4096;
                let valid = entry.floor_char_boundary(cut);
                entry.drain(..valid);
            }
            let snapshot = entry.clone();
            if chars.contains('\n') || chars.contains('\r') {
                map.remove(&params.session_id);
            }
            snapshot
        } else {
            chars.to_string()
        };
        let risk = if is_poll_only {
            RiskLevel::Low
        } else {
            classify_command(&combined_for_risk)
        };
        let decision = if is_poll_only {
            PolicyDecision::Allow
        } else {
            decide_command_policy(mode, risk)
        };
        let summary = if is_poll_only {
            format!("Ler saida da sessao #{}", params.session_id)
        } else {
            format!("Enviar stdin para sessao #{}: {}", params.session_id, chars.trim())
        };
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();

        if decision == PolicyDecision::RequireApproval {
            let deferred = DeferredAction::WriteStdin {
                params: params.clone(),
            };
            let detail_json = serde_json::to_string_pretty(&deferred).unwrap_or_default();
            return self
                .gate_and_run(
                    "write_stdin",
                    None,
                    &summary,
                    &detail_json,
                    risk,
                    &req_preview,
                    started,
                    deferred,
                )
                .await;
        }

        let res = self.run_write_stdin(&params).await;
        self.finish_audited(
            "write_stdin",
            None,
            &summary,
            risk,
            "auto_allow",
            started,
            &req_preview,
            res,
        )
    }

    #[tool(description = "Aplica patches estruturados no formato Codex (*** Begin Patch ... *** End Patch) para criar, atualizar, mover ou excluir arquivos em pastas autorizadas.")]
    async fn apply_patch(
        &self,
        Parameters(params): Parameters<ApplyPatchParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let workspaces = match self.core.list_workspaces() {
            Ok(w) => w,
            Err(e) => {
                return Ok(self.early_tool_err(
                    "apply_patch",
                    started,
                    "WORKSPACE_ERROR",
                    &format!("Erro ao ler pastas: {e}"),
                    None,
                ))
            }
        };
        let prepared = match prepare_patch(&workspaces, &params.input) {
            Ok(p) => p,
            Err(e) => {
                return Ok(self.early_tool_err(
                    "apply_patch",
                    started,
                    "PATCH_PREPARE_FAILED",
                    &e.to_string(),
                    None,
                ))
            }
        };

        let mode = self.core.approval_mode().unwrap_or(crate::models::ApprovalMode::Default);
        let (risk, decision) =
            decide_patch_policy(mode, prepared.has_deletions, prepared.touches_sensitive);
        let ws_path = prepared.primary_workspace.clone();
        let diff_preview = if prepared.touches_sensitive {
            format!(
                "(patch em arquivo sensivel omitido do historico — {} operacao(oes) em {})",
                prepared.ops.len(),
                ws_path
            )
        } else {
            prepared.unified_preview.clone()
        };
        let summary = format!("Aplicar patch em {}", ws_path);
        let req_preview = diff_preview.clone();

        if decision == PolicyDecision::RequireApproval {
            let expected_before_hashes: Vec<(String, Option<String>)> = prepared
                .expected_before_hashes
                .iter()
                .map(|(p, h)| (p.to_string_lossy().to_string(), h.clone()))
                .collect();
            let deferred = DeferredAction::ApplyPatch {
                params,
                diff_preview: diff_preview.clone(),
                expected_before_hashes,
            };
            let detail_json = if prepared.touches_sensitive {
                serde_json::json!({
                    "tool": "apply_patch",
                    "sensitive": true,
                    "summary": diff_preview,
                })
                .to_string()
            } else {
                serde_json::to_string_pretty(&deferred).unwrap_or_default()
            };
            return self
                .gate_and_run(
                    "apply_patch",
                    Some(&ws_path),
                    &summary,
                    &detail_json,
                    risk,
                    &req_preview,
                    started,
                    deferred,
                )
                .await;
        }

        let res = self
            .execute_patch_with_backup(prepared)
            .map(|txt| CallToolResult::success(vec![ContentBlock::text(txt)]));
        self.finish_audited(
            "apply_patch",
            Some(&ws_path),
            &summary,
            risk,
            "auto_allow",
            started,
            &req_preview,
            res,
        )
    }

    #[tool(description = "Le o conteudo numerado de um arquivo (`path`) ou de varios arquivos em lote numa unica chamada (`paths: [...]`) dentro das pastas autorizadas (com cache em RAM validado, start_line, end_line e force).")]
    async fn read_file(
        &self,
        Parameters(params): Parameters<ReadFileParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let target_paths = collect_read_paths(&params);
        if target_paths.is_empty() {
            return Ok(tool_err(
                "Informe 'path' ou 'paths' com ao menos um caminho de arquivo para ler."
                    .to_string(),
            ));
        }

        let workspaces = match self.core.list_workspaces() {
            Ok(w) => w,
            Err(e) => return Ok(tool_err(format!("Erro ao ler pastas: {e}"))),
        };
        let cache = Arc::clone(&self.core.cache);
        let paths_clone = target_paths.clone();
        let wss_clone = workspaces.clone();
        let (inspected, any_sensitive) = match tokio::task::spawn_blocking(move || {
            inspect_read_batch_with_cache(&cache, &wss_clone, &paths_clone)
        })
        .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return Ok(tool_err(e.to_string())),
            Err(e) => return Ok(tool_err(format!("Falha interna em read_file: {e}"))),
        };
        let ws_path = inspected
            .iter()
            .find_map(|(_, ok_opt, _)| ok_opt.as_ref().map(|(_, w)| w.clone()))
            .unwrap_or_default();

        let mode = self.core.approval_mode().unwrap_or(crate::models::ApprovalMode::Default);
        let (risk, decision) = decide_read_policy(mode, any_sensitive);
        let summary = if target_paths.len() == 1 {
            format!("Ler arquivo: {}", target_paths[0])
        } else {
            format!(
                "Ler {} arquivos em lote: {}",
                target_paths.len(),
                target_paths.join(", ")
            )
        };
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();

        if decision == PolicyDecision::RequireApproval {
            let deferred = DeferredAction::ReadFile { params };
            let detail_json = serde_json::to_string_pretty(&deferred).unwrap_or_default();
            return self
                .gate_and_run(
                    "read_file",
                    Some(&ws_path),
                    &summary,
                    &detail_json,
                    risk,
                    &req_preview,
                    started,
                    deferred,
                )
                .await;
        }

        let chat_map = self.snapshot_chat_bindings_for_batch(&inspected);
        let cache = Arc::clone(&self.core.cache);
        let params_clone = params.clone();
        let res = tokio::task::spawn_blocking(move || {
            execute_read_batch_with_cache(&cache, &inspected, &params_clone, &chat_map)
        })
        .await
        .map_err(|e| anyhow::anyhow!("Falha interna em read_file: {e}"))
        .and_then(|r| r)
        .map(CallToolResult::success);
        self.finish_audited(
            "read_file",
            Some(&ws_path),
            &summary,
            risk,
            "auto_allow",
            started,
            &req_preview,
            res,
        )
    }

    #[tool(description = "Carrega uma imagem local autorizada do workspace (.png, .jpg, .jpeg, .webp, .gif) para inspecao visual no modelo.")]
    async fn view_image(
        &self,
        Parameters(params): Parameters<ViewImageParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let workspaces = match self.core.list_workspaces() {
            Ok(w) => w,
            Err(e) => return Ok(tool_err(format!("Erro ao ler pastas: {e}"))),
        };
        let (resolved, ws) = match resolve_in_workspaces(&workspaces, Some(&params.path), false) {
            Ok(v) => v,
            Err(e) => return Ok(tool_err(e.to_string())),
        };
        if !resolved.is_file() {
            return Ok(tool_err(format!(
                "O caminho nao e um arquivo de imagem: {}",
                resolved.display()
            )));
        }
        let sensitive = is_sensitive_path(&resolved);
        let mode = self.core.approval_mode().unwrap_or(crate::models::ApprovalMode::Default);
        let (risk, decision) = decide_read_policy(mode, sensitive);
        let summary = format!("Visualizar imagem: {}", params.path);
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();

        if decision == PolicyDecision::RequireApproval {
            let deferred = DeferredAction::ViewImage { params };
            let detail_json = serde_json::to_string_pretty(&deferred).unwrap_or_default();
            return self
                .gate_and_run(
                    "view_image",
                    Some(&ws.path),
                    &summary,
                    &detail_json,
                    risk,
                    &req_preview,
                    started,
                    deferred,
                )
                .await;
        }

        let img = match read_image_asset(&workspaces, &params.path, params.max_bytes) {
            Ok(i) => i,
            Err(e) => return Ok(tool_err(e.to_string())),
        };

        let ok = Ok(CallToolResult::success(vec![
            ContentBlock::text(format!(
                "Imagem carregada: {} ({}, {} bytes)",
                img.resolved_display, img.mime_type, img.bytes_len
            )),
            ContentBlock::image(img.base64_data, img.mime_type),
        ]));
        self.finish_audited(
            "view_image",
            Some(&img.workspace_path),
            &summary,
            risk,
            "auto_allow",
            started,
            &req_preview,
            ok,
        )
    }

    #[tool(description = "Lista arquivos e subpastas dentro de uma pasta autorizada respeitando .gitignore.")]
    async fn list_dir(
        &self,
        Parameters(params): Parameters<ListDirParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let workspaces = match self.core.list_workspaces() {
            Ok(w) => w,
            Err(e) => return Ok(tool_err(format!("Erro ao ler pastas: {e}"))),
        };
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();
        let cache = Arc::clone(&self.core.cache);
        let path_arg = params.path.clone();
        let depth_arg = params.depth;
        let offset_arg = params.offset;
        let limit_arg = params.limit;
        let out = tokio::task::spawn_blocking(move || {
            cache.list_dir_paged(
                &workspaces,
                path_arg.as_deref(),
                depth_arg,
                offset_arg,
                limit_arg,
            )
        })
        .await;
        match out {
            Ok(Ok((text, ws_path))) => {
                let target_label = params
                    .path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != ".")
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        std::path::Path::new(&ws_path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&ws_path)
                            .to_string()
                    });
                let summary = format!("Listar diretorio: {target_label}");
                self.finish_audited(
                    "list_dir",
                    Some(&ws_path),
                    &summary,
                    RiskLevel::Low,
                    "auto_allow",
                    started,
                    &req_preview,
                    Ok(CallToolResult::success(vec![ContentBlock::text(text)])),
                )
            }
            Ok(Err(e)) => Ok(tool_err(e.to_string())),
            Err(e) => Ok(tool_err(format!("Falha interna em list_dir: {e}"))),
        }
    }

    #[tool(description = "Busca texto/regex nos arquivos de uma pasta autorizada respeitando .gitignore. Combine varios termos numa unica chamada usando alternancia regex `|` (ex: \"termoA|termoB\") para evitar buscas separadas.")]
    async fn grep_files(
        &self,
        Parameters(params): Parameters<GrepFilesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let workspaces = match self.core.list_workspaces() {
            Ok(w) => w,
            Err(e) => return Ok(tool_err(format!("Erro ao ler pastas: {e}"))),
        };
        let summary = format!("Buscar regex '{}'", params.pattern);
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();
        let cache = Arc::clone(&self.core.cache);
        let pattern = params.pattern.clone();
        let path_arg = params.path.clone();
        let glob_arg = params.glob.clone();
        let ci = params.case_insensitive.unwrap_or(false);
        let files_only = params.files_only.unwrap_or(false);
        let offset = params.offset.unwrap_or(0);
        let requested_limit = params.limit;
        let fetch_limit = if files_only || offset > 0 {
            Some(300)
        } else {
            requested_limit
        };
        let out = tokio::task::spawn_blocking(move || {
            cache.grep_files_cached(
                &workspaces,
                &pattern,
                path_arg.as_deref(),
                glob_arg.as_deref(),
                ci,
                fetch_limit,
                || {
                    grep_in_workspace(
                        &workspaces,
                        &pattern,
                        path_arg.as_deref(),
                        glob_arg.as_deref(),
                        ci,
                        fetch_limit,
                    )
                },
            )
        })
        .await;
        match out {
            Ok(Ok((text, ws_path))) => {
                let final_text = postprocess_grep_output(
                    &text,
                    files_only,
                    offset,
                    requested_limit.unwrap_or(100),
                );
                self.finish_audited(
                    "grep_files",
                    Some(&ws_path),
                    &summary,
                    RiskLevel::Low,
                    "auto_allow",
                    started,
                    &req_preview,
                    Ok(CallToolResult::success(vec![ContentBlock::text(final_text)])),
                )
            }
            Ok(Err(e)) => Ok(self.early_tool_err("grep_files", started, "GREP_ERROR", &e.to_string(), None)),
            Err(e) => Ok(self.early_tool_err("grep_files", started, "INTERNAL_ERROR", &format!("Falha interna em grep_files: {e}"), None)),
        }
    }

    #[tool(description = "Localiza arquivos por padrao de nome/glob dentro de uma pasta autorizada.")]
    async fn find_files(
        &self,
        Parameters(params): Parameters<FindFilesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let workspaces = match self.core.list_workspaces() {
            Ok(w) => w,
            Err(e) => return Ok(tool_err(format!("Erro ao ler pastas: {e}"))),
        };
        let summary = format!("Localizar arquivos '{}'", params.pattern);
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();
        let cache = Arc::clone(&self.core.cache);
        let pattern = params.pattern.clone();
        let path_arg = params.path.clone();
        let offset_arg = params.offset;
        let limit_arg = params.limit;
        let out = tokio::task::spawn_blocking(move || {
            cache.find_files_paged(
                &workspaces,
                &pattern,
                path_arg.as_deref(),
                offset_arg,
                limit_arg,
            )
        })
        .await;
        match out {
            Ok(Ok((text, ws_path))) => self.finish_audited(
                "find_files",
                Some(&ws_path),
                &summary,
                RiskLevel::Low,
                "auto_allow",
                started,
                &req_preview,
                Ok(CallToolResult::success(vec![ContentBlock::text(text)])),
            ),
            Ok(Err(e)) => Ok(tool_err(e.to_string())),
            Err(e) => Ok(tool_err(format!("Falha interna em find_files: {e}"))),
        }
    }

    #[tool(description = "Abre uma URL no Microsoft Edge headless nativo e opcionalmente executa uma sequencia de acoes estilo Playwright (click, fill, type, press, wait, wait_for, scroll, navigate, eval) antes de capturar DOM, seletores CSS, erros de console JS e screenshot PNG.")]
    async fn browser_inspect(
        &self,
        Parameters(params): Parameters<BrowserInspectParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        if let Err(msg) = is_valid_http_url(&params.url) {
            return Ok(self.early_tool_err("browser_inspect", started, "INVALID_URL", &msg, None));
        }

        let mode = self.core.approval_mode().unwrap_or(crate::models::ApprovalMode::Default);
        let (mut risk, mut decision) =
            decide_browser_policy_with_mcp_port(mode, &params.url, Some(self.core.mcp_port));

        if let Some(actions) = params.actions.as_deref() {
            for act in actions {
                match act {
                    BrowserAction::Navigate { url } => {
                        if let Err(msg) = is_valid_http_url(url) {
                            return Ok(self.early_tool_err(
                                "browser_inspect",
                                started,
                                "INVALID_URL",
                                &msg,
                                None,
                            ));
                        }
                        let (r, d) =
                            decide_browser_policy_with_mcp_port(mode, url, Some(self.core.mcp_port));
                        if matches!((risk, r), (RiskLevel::Low, RiskLevel::Medium | RiskLevel::High) | (RiskLevel::Medium, RiskLevel::High)) {
                            risk = r;
                        }
                        if d == PolicyDecision::RequireApproval {
                            decision = PolicyDecision::RequireApproval;
                        }
                    }
                    BrowserAction::Eval { .. } => {
                        if risk == RiskLevel::Low {
                            risk = RiskLevel::Medium;
                        }
                        if matches!(
                            mode,
                            crate::models::ApprovalMode::RequestReview | crate::models::ApprovalMode::Default
                        ) {
                            decision = PolicyDecision::RequireApproval;
                        }
                    }
                    _ => {}
                }
            }
        }

        let summary = format!("Inspecionar pagina: {}", params.url);
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();

        if decision == PolicyDecision::RequireApproval {
            let deferred = DeferredAction::BrowserInspect { params };
            let detail_json = serde_json::to_string_pretty(&deferred).unwrap_or_default();
            return self
                .gate_and_run(
                    "browser_inspect",
                    None,
                    &summary,
                    &detail_json,
                    risk,
                    &req_preview,
                    started,
                    deferred,
                )
                .await;
        }

        let res = self.run_browser_inspect(&params).await;
        self.finish_audited(
            "browser_inspect",
            None,
            &summary,
            risk,
            "auto_allow",
            started,
            &req_preview,
            res,
        )
    }

    fn resolve_session_workspace(&self, workspace: Option<&str>) -> Result<Option<String>, String> {
        let workspaces = self
            .core
            .list_workspaces()
            .map_err(|e| format!("Erro ao ler pastas: {e}"))?;
        match workspace.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => resolve_in_workspaces(&workspaces, Some(raw), false)
                .map(|(_, ws)| Some(ws.path))
                .map_err(|e| e.to_string()),
            None => Ok(active_workspace(&workspaces).map(|w| w.path.clone())),
        }
    }

    fn resolve_bound_chat_for_ws(&self, ws_key: &str) -> Option<i64> {
        let candidate = self
            .chat_bindings
            .lock()
            .ok()
            .and_then(|g| g.by_workspace.get(ws_key).copied());
        if let Some(cid) = candidate {
            if matches!(self.core.db.get_chat_session(cid), Ok(Some(_))) {
                return Some(cid);
            }
            if let Ok(mut guard) = self.chat_bindings.lock() {
                guard.by_workspace.remove(ws_key);
            }
        }
        None
    }

    fn format_turn_started_result(
        &self,
        session: crate::models::ChatSession,
        turn: crate::models::ChatTurn,
    ) -> CallToolResult {
        if let Ok(mut guard) = self.chat_bindings.lock() {
            guard.last_chat_id = Some(session.id);
            let key = ws_binding_key(session.workspace_path.as_deref());
            guard.by_workspace.insert(key.clone(), session.id);
            guard
                .redirected_from_chat_to_ws
                .retain(|(_, k), _| k != &key);
        }
        // Refresh directory/grep caches on each new prompt/turn so external edits are always visible.
        self.core
            .cache
            .bump_workspace(session.workspace_path.as_deref());
        self.core.notify_ui();
        let agents_md = session
            .workspace_path
            .as_deref()
            .and_then(|ws| self.core.cache.load_workspace_agents_md(ws));
        let mut payload = serde_json::json!({
            "chat_id": session.id,
            "session_id": session.id,
            "turn_id": turn.id,
            "title": session.title,
            "turn_message": turn.message,
            "workspace_path": session.workspace_path,
            "started_at": turn.started_at,
            "status": turn.status,
            "message": format!(
                "Chat '{}' (#{}) ativo na pasta '{}' com turno #{}. Em novas mensagens desta pasta, use start_turn(chat_id={}, message='...'); ao mudar para outra pasta/repo, chame start_chat nessa nova pasta.",
                session.title,
                session.id,
                session.workspace_path.as_deref().unwrap_or("sem pasta"),
                turn.id,
                session.id
            ),
        });
        if let Some(doc) = agents_md {
            let doc_hash = crate::snapshots::sha256_hex(doc.as_bytes());
            let prev = if let Ok(mut guard) = self.chat_bindings.lock() {
                guard.injected_agents_hashes.insert(session.id, doc_hash.clone())
            } else {
                None
            };
            if prev.as_deref() == Some(doc_hash.as_str()) {
                payload["agents_md_status"] = serde_json::json!("unchanged");
            } else if prev.is_some() {
                payload["agents_md_status"] = serde_json::json!("updated");
                payload["agents_md"] = serde_json::Value::String(doc);
            } else {
                payload["agents_md_status"] = serde_json::json!("injected");
                payload["agents_md"] = serde_json::Value::String(doc);
            }
        }
        CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string(&payload).unwrap_or_default(),
        )])
    }

    fn finish_turn_impl(&self, params: FinishChatParams) -> Result<CallToolResult, rmcp::ErrorData> {
        let active_ws_key = self
            .core
            .list_workspaces()
            .ok()
            .and_then(|wss| active_workspace(&wss).map(|w| w.path.clone()))
            .map(|p| ws_binding_key(Some(&p)))
            .unwrap_or_else(|| "__none__".to_string());

        let fallback_chat_id = match params.session_id {
            Some(sid) => {
                let redirected = self.chat_bindings.lock().ok().and_then(|g| {
                    g.redirected_from_chat_to_ws
                        .get(&(sid, active_ws_key.clone()))
                        .copied()
                });
                let candidate = redirected.unwrap_or(sid);
                match self.core.db.get_chat_session(candidate) {
                    Ok(Some(_)) => Some(candidate),
                    _ => None,
                }
            }
            None => {
                let candidate = self.chat_bindings.lock().ok().and_then(|g| g.last_chat_id);
                candidate.filter(|cid| matches!(self.core.db.get_chat_session(*cid), Ok(Some(_))))
            }
        };
        match self
            .core
            .db
            .finish_chat_turn(fallback_chat_id, params.turn_id, params.summary.as_deref())
        {
            Ok((session, turn_opt)) => {
                self.core.desktop.end_idle_window();
                self.core.notify_ui();
                let ref_started = turn_opt
                    .as_ref()
                    .map(|t| t.started_at.as_str())
                    .unwrap_or(session.started_at.as_str());
                let ref_ended = turn_opt
                    .as_ref()
                    .and_then(|t| t.ended_at.as_deref())
                    .or(session.ended_at.as_deref());
                let duration_ms = match (
                    chrono::DateTime::parse_from_rfc3339(ref_started),
                    ref_ended.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()),
                ) {
                    (Ok(start), Some(end)) => (end - start).num_milliseconds().max(0),
                    _ => 0,
                };
                let payload = serde_json::json!({
                    "chat_id": session.id,
                    "session_id": session.id,
                    "turn_id": turn_opt.as_ref().map(|t| t.id),
                    "title": session.title,
                    "workspace_path": session.workspace_path,
                    "started_at": ref_started,
                    "ended_at": ref_ended,
                    "duration_ms": duration_ms,
                    "status": "completed",
                    "summary": turn_opt.as_ref().and_then(|t| t.summary.clone()).or(session.summary),
                    "message": format!("Turno concluido no chat '{}' (#{}) em {} ms. Para o proximo pedido nesta pasta, chame start_turn(chat_id={}).", session.title, session.id, duration_ms, session.id),
                });
                Ok(CallToolResult::success(vec![ContentBlock::text(
                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                )]))
            }
            Err(e) => Ok(tool_err(e.to_string())),
        }
    }

    #[tool(description = "Cria um chat nomeado na sidebar (apenas na 1a mensagem de uma nova conversa ou nova pasta no ChatGPT Web) e abre o 1o turno com `message` na timeline sem duplicar o titulo. Retorna chat_id e turn_id.")]
    async fn start_chat(
        &self,
        Parameters(params): Parameters<StartChatParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let resolved_ws_path = match self.resolve_session_workspace(params.workspace.as_deref()) {
            Ok(p) => p,
            Err(e) => return Ok(tool_err(e)),
        };
        let ws_key = ws_binding_key(resolved_ws_path.as_deref());

        let existing_chat_id = if params.new_chat == Some(true) {
            None
        } else if let Some(explicit_id) = params.session_id {
            match self.core.db.get_chat_session(explicit_id) {
                Ok(Some(sess))
                    if crate::db::workspaces_match(
                        sess.workspace_path.as_deref(),
                        resolved_ws_path.as_deref(),
                    ) =>
                {
                    Some(explicit_id)
                }
                Ok(Some(_)) => self.resolve_bound_chat_for_ws(&ws_key),
                _ => None,
            }
        } else {
            self.resolve_bound_chat_for_ws(&ws_key)
        };

        match self.core.db.start_chat_and_turn(
            existing_chat_id,
            &params.title,
            params.message.as_deref(),
            resolved_ws_path.as_deref(),
        ) {
            Ok((session, turn)) => Ok(self.format_turn_started_result(session, turn)),
            Err(e) => Ok(tool_err(e.to_string())),
        }
    }

    #[tool(description = "Abre um novo turno/mensagem dentro do chat atual (`chat_id`) para novas perguntas na mesma conversa e mesma pasta sem duplicar o chat na sidebar.")]
    async fn start_turn(
        &self,
        Parameters(params): Parameters<StartTurnParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let resolved_ws_path = match self.resolve_session_workspace(params.workspace.as_deref()) {
            Ok(p) => p,
            Err(e) => return Ok(tool_err(e)),
        };
        let ws_key = ws_binding_key(resolved_ws_path.as_deref());

        let (target_chat_id, redirected_from): (Option<i64>, Option<(i64, String)>) =
            if let Some(cid) = params.chat_id {
                match self.core.db.get_chat_session(cid) {
                    Ok(Some(sess))
                        if crate::db::workspaces_match(
                            sess.workspace_path.as_deref(),
                            resolved_ws_path.as_deref(),
                        ) =>
                    {
                        (Some(cid), None)
                    }
                    Ok(Some(_)) => {
                        let bound = self
                            .chat_bindings
                            .lock()
                            .ok()
                            .and_then(|g| {
                                g.redirected_from_chat_to_ws
                                    .get(&(cid, ws_key.clone()))
                                    .copied()
                                    .or_else(|| g.by_workspace.get(&ws_key).copied())
                            })
                            .filter(|id| {
                                matches!(self.core.db.get_chat_session(*id), Ok(Some(_)))
                            });
                        match bound {
                            Some(b_id) => (Some(b_id), None),
                            None => (Some(cid), Some((cid, ws_key.clone()))),
                        }
                    }
                    _ => (self.resolve_bound_chat_for_ws(&ws_key), None),
                }
            } else {
                (self.resolve_bound_chat_for_ws(&ws_key), None)
            };

        match self.core.db.start_turn(
            target_chat_id,
            &params.message,
            resolved_ws_path.as_deref(),
        ) {
            Ok((session, turn)) => {
                if let Some((orig_id, key)) = redirected_from {
                    if session.id != orig_id {
                        if let Ok(mut guard) = self.chat_bindings.lock() {
                            guard
                                .redirected_from_chat_to_ws
                                .insert((orig_id, key), session.id);
                        }
                    }
                }
                Ok(self.format_turn_started_result(session, turn))
            }
            Err(e) => Ok(tool_err(e.to_string())),
        }
    }

    #[tool(description = "Finaliza o turno atual (mantendo o chat pronto para novas mensagens via start_turn) e registra o bloco 'Trabalhou por X'.")]
    async fn finish_turn(
        &self,
        Parameters(params): Parameters<FinishChatParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        self.finish_turn_impl(params)
    }

    #[tool(description = "Desktop Automation MCP (Codex Computer Use) para interagir com programas e interfaces graficas do Windows: screenshot, list_windows, focus_window, click, double_click, right_click, move, drag, scroll, type, keypress e wait.")]
    async fn computer_use(
        &self,
        Parameters(params): Parameters<ComputerUseParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let mode = self
            .core
            .approval_mode()
            .unwrap_or(crate::models::ApprovalMode::Default);
        let (mut risk, mut decision) = decide_computer_use_policy(mode, &params.action);
        if let Some(batch) = params.actions.as_deref() {
            for step in batch {
                let (sr, sd) = decide_computer_use_policy(mode, &step.action);
                if matches!(
                    (risk, sr),
                    (RiskLevel::Low, RiskLevel::Medium | RiskLevel::High)
                        | (RiskLevel::Medium, RiskLevel::High)
                ) {
                    risk = sr;
                }
                if sd == PolicyDecision::RequireApproval {
                    decision = PolicyDecision::RequireApproval;
                }
            }
        }
        let summary = format!("Desktop ({}): {}", params.action, params.window_query.as_deref().unwrap_or_else(|| params.text.as_deref().unwrap_or("tela Windows")));
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();

        if self.core.desktop.is_aborted() {
            return self.finish_audited(
                "computer_use",
                None,
                &summary,
                risk,
                "aborted",
                started,
                &req_preview,
                Err(anyhow::anyhow!(
                    "EXECUCAO INTERROMPIDA PELO USUARIO (tecla Esc). Pare imediatamente de usar computer_use e aguarde o usuario clicar em 'Reativar' no ChatGPT Code."
                )),
            );
        }

        if decision == PolicyDecision::RequireApproval {
            let deferred = DeferredAction::ComputerUse { params };
            let detail_json = serde_json::to_string_pretty(&deferred).unwrap_or_default();
            return self
                .gate_and_run(
                    "computer_use",
                    None,
                    &summary,
                    &detail_json,
                    risk,
                    &req_preview,
                    started,
                    deferred,
                )
                .await;
        }

        let res = self.run_computer_use(&params).await;
        self.finish_audited(
            "computer_use",
            None,
            &summary,
            risk,
            "auto_allow",
            started,
            &req_preview,
            res,
        )
    }

    #[tool(description = "Lista ou consulta o inputSchema das ferramentas oficiais do Roblox Studio MCP (Luau, cenas 3D, meshes, materiais, scripts, assets e testes).")]
    async fn roblox_list_tools(
        &self,
        Parameters(params): Parameters<RobloxListToolsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();
        let summary = match params.tool_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => format!("Roblox schema: {name}"),
            None => match params.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(q) => format!("Roblox listar tools ({q})"),
                None => "Roblox listar tools".to_string(),
            },
        };
        if !self.core.db.is_armed().unwrap_or(false) {
            return self.finish_audited(
                "roblox_list_tools",
                None,
                &summary,
                RiskLevel::Low,
                "blocked_disarmed",
                started,
                &req_preview,
                Err(anyhow::anyhow!(
                    "ChatGPT Code esta pausado pelo usuario no desktop."
                )),
            );
        }

        let res = self
            .core
            .roblox
            .list_tools(
                params.query.as_deref(),
                params.tool_name.as_deref(),
                params.refresh.unwrap_or(false),
            )
            .await
            .map(|text| CallToolResult::success(vec![ContentBlock::text(text)]));

        self.finish_audited(
            "roblox_list_tools",
            None,
            &summary,
            RiskLevel::Low,
            "auto_allow",
            started,
            &req_preview,
            res,
        )
    }

    #[tool(description = "Executa uma ferramenta oficial do Roblox Studio MCP via StudioMCP.exe (ex: execute_luau, generate_scene, generate_mesh, generate_material, multi_edit, search_game_tree, insert_asset, start_stop_play). Consulte o schema antes com roblox_list_tools.")]
    async fn roblox_call_tool(
        &self,
        Parameters(params): Parameters<RobloxCallToolParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let tool_target = params.tool_name.trim().to_string();
        let summary = if tool_target.is_empty() {
            "Roblox Studio".to_string()
        } else {
            format!("Roblox: {tool_target}")
        };
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();
        let mode = self
            .core
            .approval_mode()
            .unwrap_or(crate::models::ApprovalMode::Default);
        let (risk, decision) = decide_roblox_policy(mode, &tool_target);

        if !self.core.db.is_armed().unwrap_or(false) {
            return self.finish_audited(
                "roblox_call_tool",
                None,
                &summary,
                risk,
                "blocked_disarmed",
                started,
                &req_preview,
                Err(anyhow::anyhow!(
                    "ChatGPT Code esta pausado pelo usuario no desktop."
                )),
            );
        }

        if tool_target.is_empty() {
            return self.finish_audited(
                "roblox_call_tool",
                None,
                &summary,
                risk,
                "invalid_input",
                started,
                &req_preview,
                Err(anyhow::anyhow!(
                    "Informe 'tool_name' nao vazio (use roblox_list_tools para listar os nomes)."
                )),
            );
        }

        if decision == PolicyDecision::RequireApproval {
            let deferred = DeferredAction::RobloxCallTool { params };
            let detail_json = serde_json::to_string_pretty(&deferred).unwrap_or_default();
            return self
                .gate_and_run(
                    "roblox_call_tool",
                    None,
                    &summary,
                    &detail_json,
                    risk,
                    &req_preview,
                    started,
                    deferred,
                )
                .await;
        }

        let res = self.run_roblox_call_tool(&params).await;
        self.finish_audited(
            "roblox_call_tool",
            None,
            &summary,
            risk,
            "auto_allow",
            started,
            &req_preview,
            res,
        )
    }

    #[tool(description = "Verifica se uma solicitacao de aprovacao pendente (#approval_id) foi aprovada no app ChatGPT Code e executa a acao pendente.")]
    async fn check_approval(
        &self,
        Parameters(params): Parameters<CheckApprovalParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let wait = match self
            .core
            .approvals
            .wait_existing(&self.core.db, params.approval_id, 12)
            .await
        {
            Ok(w) => w,
            Err(e) => return Ok(tool_err(e.to_string())),
        };

        match wait {
            ApprovalWaitResult::Approved(approved_id) => {
                let Some(claimed) = (match self.core.db.claim_approved_action(approved_id) {
                    Ok(c) => c,
                    Err(e) => return Ok(tool_err(e.to_string())),
                }) else {
                    return Ok(tool_err(format!(
                        "Aprovacao #{} ja foi executada ou nao esta mais disponivel.",
                        params.approval_id
                    )));
                };
                self.core.notify_ui();
                let deferred: DeferredAction = match serde_json::from_str(&claimed.detail_json) {
                    Ok(d) => d,
                    Err(e) => return Ok(tool_err(format!("Payload de aprovacao invalido: {e}"))),
                };
                let claimed_risk = match claimed.risk_level.as_str() {
                    "high" => RiskLevel::High,
                    "low" => RiskLevel::Low,
                    _ => RiskLevel::Medium,
                };
                let (claimed_ws, claimed_preview) = match &deferred {
                    DeferredAction::ExecCommand { resolved_workdir, .. } => {
                        (Some(resolved_workdir.clone()), claimed.detail_json.clone())
                    }
                    DeferredAction::ApplyPatch { diff_preview, .. } => (None, diff_preview.clone()),
                    _ => (None, claimed.detail_json.clone()),
                };
                let res = self.execute_deferred(deferred).await;
                self.finish_audited(
                    &claimed.tool_name,
                    claimed_ws.as_deref(),
                    &claimed.summary,
                    claimed_risk,
                    "approved_by_user",
                    started,
                    &claimed_preview,
                    res,
                )
            }
            ApprovalWaitResult::Denied => {
                self.core.notify_ui();
                Ok(tool_err(format!(
                    "Solicitacao #{} foi negada ou expirou no ChatGPT Code.",
                    params.approval_id
                )))
            }
            ApprovalWaitResult::TimedOutWaiting(pending) => Ok(CallToolResult::success(vec![
                ContentBlock::text(format!(
                    "PENDING_APPROVAL #{}: Ainda aguardando o usuario aprovar '{}' no aplicativo ChatGPT Code no Windows. Peca para aprovar e tente check_approval(approval_id={}) novamente.",
                    pending.id, pending.summary, pending.id
                )),
            ])),
        }
    }

    #[tool(description = "Gerencia processos e sessoes de terminal (list, status, logs paginados com offset/limit, kill de arvore de processos e cleanup_orphans).")]
    async fn process_manage(
        &self,
        Parameters(params): Parameters<ProcessManageParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let action = params.action.trim().to_ascii_lowercase();
        let req_preview = serde_json::to_string_pretty(&params).unwrap_or_default();

        match action.as_str() {
            "list" => {
                let ws_filter = match params.workspace.as_deref() {
                    Some(raw) if !raw.trim().is_empty() => {
                        let workspaces = match self.core.list_workspaces() {
                            Ok(w) => w,
                            Err(e) => return Ok(tool_err(e.to_string())),
                        };
                        let (resolved, _) = match resolve_in_workspaces(&workspaces, Some(raw), false) {
                            Ok(r) => r,
                            Err(e) => return Ok(tool_err(e.to_string())),
                        };
                        Some(crate::db::normalize_workspace_key(&resolved.to_string_lossy()))
                    }
                    _ => None,
                };
                let mut procs = self.core.pty.list_processes().await;
                if let Some(ref wk) = ws_filter {
                    procs.retain(|p| {
                        p.workspace_key
                            .as_deref()
                            .is_some_and(|pk| pk == wk || pk.starts_with(&format!("{wk}/")))
                    });
                }
                let text = serde_json::to_string(&procs).unwrap_or_default();
                self.finish_audited(
                    "process_manage",
                    None,
                    &format!("Listar processos ({})", procs.len()),
                    RiskLevel::Low,
                    "auto_allow",
                    started,
                    &req_preview,
                    Ok(CallToolResult::success(vec![ContentBlock::text(text)])),
                )
            }
            "status" => {
                let Some(sid) = params.session_id else {
                    return Ok(self.early_tool_err("process_manage", started, "MISSING_PARAM", "Informe 'session_id' para status.", None));
                };
                if let Err(e) = self.ensure_session_authorized(sid).await {
                    return Ok(self.early_tool_err("process_manage", started, "SESSION_UNAUTHORIZED", &e.to_string(), None));
                }
                let res = self
                    .core
                    .pty
                    .session_status(sid)
                    .await
                    .map(|st| {
                        CallToolResult::success(vec![ContentBlock::text(
                            serde_json::to_string(&st).unwrap_or_default(),
                        )])
                    });
                self.finish_audited(
                    "process_manage",
                    None,
                    &format!("Status do processo #{sid}"),
                    RiskLevel::Low,
                    "auto_allow",
                    started,
                    &req_preview,
                    res,
                )
            }
            "logs" => {
                let Some(sid) = params.session_id else {
                    return Ok(tool_err("Informe 'session_id' para logs.".to_string()));
                };
                if let Err(e) = self.ensure_session_authorized(sid).await {
                    return Ok(tool_err(e.to_string()));
                }
                let res = self
                    .core
                    .pty
                    .session_logs(sid, params.offset.unwrap_or(0), params.limit.unwrap_or(200))
                    .await
                    .map(|page| {
                        let header = format!(
                            "session_id: {} | alive: {} | exit_code: {:?} | linhas {}..{} de {} (has_more: {})\n",
                            page.session_id,
                            page.alive,
                            page.exit_code,
                            page.offset,
                            page.offset + page.returned,
                            page.total_lines,
                            page.has_more
                        );
                        CallToolResult::success(vec![ContentBlock::text(format!(
                            "{header}\n{}",
                            page.lines.join("\n")
                        ))])
                    });
                self.finish_audited(
                    "process_manage",
                    None,
                    &format!("Logs paginados da sessao #{sid}"),
                    RiskLevel::Low,
                    "auto_allow",
                    started,
                    &req_preview,
                    res,
                )
            }
            "kill" => {
                let Some(sid) = params.session_id else {
                    return Ok(tool_err("Informe 'session_id' para kill.".to_string()));
                };
                if let Err(e) = self.ensure_session_authorized(sid).await {
                    return Ok(tool_err(e.to_string()));
                }
                let mode = self
                    .core
                    .approval_mode()
                    .unwrap_or(crate::models::ApprovalMode::Default);
                let decision = decide_command_policy(mode, RiskLevel::Medium);
                let summary = format!("Encerrar arvore de processo #{sid}");
                if decision == PolicyDecision::RequireApproval {
                    let deferred = DeferredAction::ProcessManage { params };
                    let detail_json = serde_json::to_string_pretty(&deferred).unwrap_or_default();
                    return self
                        .gate_and_run(
                            "process_manage",
                            None,
                            &summary,
                            &detail_json,
                            RiskLevel::Medium,
                            &req_preview,
                            started,
                            deferred,
                        )
                        .await;
                }
                let res = self.run_process_manage(&params).await;
                self.finish_audited(
                    "process_manage",
                    None,
                    &summary,
                    RiskLevel::Medium,
                    "auto_allow",
                    started,
                    &req_preview,
                    res,
                )
            }
            "cleanup_orphans" => {
                let res = self.run_process_manage(&params).await;
                self.finish_audited(
                    "process_manage",
                    None,
                    "Limpar sessoes de processos orfaos/finalizados",
                    RiskLevel::Low,
                    "auto_allow",
                    started,
                    &req_preview,
                    res,
                )
            }
            other => {
                return Ok(self.early_tool_err(
                    "process_manage",
                    started,
                    "INVALID_ACTION",
                    &format!("Acao process_manage desconhecida '{other}'."),
                    Some("Use list, status, logs, kill ou cleanup_orphans."),
                ));
            }
        }
    }
}

impl GptCodeMcpServer {
    #[allow(clippy::too_many_arguments)]
    async fn gate_and_run(
        &self,
        tool_name: &str,
        workspace_path: Option<&str>,
        summary: &str,
        detail_json: &str,
        risk: RiskLevel,
        req_preview: &str,
        started: Instant,
        deferred: DeferredAction,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let core_notify = Arc::clone(&self.core);
        let wait = match self
            .core
            .approvals
            .create_and_wait(
                &self.core.db,
                tool_name,
                summary,
                detail_json,
                risk,
                12,
                move |_| {
                    core_notify.notify_ui();
                },
            )
            .await
        {
            Ok(w) => w,
            Err(e) => return Ok(tool_err(format!("Falha ao registrar aprovacao: {e}"))),
        };

        match wait {
            ApprovalWaitResult::Approved(approval_id) => {
                let Some(_) = (match self.core.db.claim_approved_action(approval_id) {
                    Ok(c) => c,
                    Err(e) => return Ok(tool_err(e.to_string())),
                }) else {
                    return Ok(tool_err(format!(
                        "Aprovacao #{approval_id} ja foi executada ou nao esta mais disponivel."
                    )));
                };
                self.core.notify_ui();
                let res = self.execute_deferred(deferred).await;
                self.finish_audited(
                    tool_name,
                    workspace_path,
                    summary,
                    risk,
                    "approved_by_user",
                    started,
                    req_preview,
                    res,
                )
            }
            ApprovalWaitResult::Denied => {
                let _ = self.core.db.record_audit(
                    tool_name,
                    workspace_path,
                    summary,
                    risk.as_str(),
                    "denied_by_user",
                    "denied",
                    started.elapsed().as_millis() as i64,
                    req_preview,
                    "Negado pelo usuario.",
                );
                self.core.notify_ui();
                Ok(tool_err(format!("Acao negada pelo usuario: {summary}")))
            }
            ApprovalWaitResult::TimedOutWaiting(pending) => {
                let _ = self.core.db.record_audit(
                    tool_name,
                    workspace_path,
                    summary,
                    risk.as_str(),
                    "pending_approval",
                    "pending",
                    started.elapsed().as_millis() as i64,
                    req_preview,
                    &format!("Aguardando aprovacao #{}", pending.id),
                );
                self.core.notify_ui();
                Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                    "PENDING_APPROVAL #{}: Esta operacao exige aprovacao manual no aplicativo ChatGPT Code ({}). Peca ao usuario para clicar em Aprovar na aba Aprovacoes e depois chame check_approval(approval_id={}).",
                    pending.id, pending.summary, pending.id
                ))]))
            }
        }
    }

    fn snapshot_chat_bindings_for_batch(
        &self,
        inspected: &[ReadBatchItem],
    ) -> HashMap<String, i64> {
        let mut out = HashMap::new();
        for (_, ok_opt, _) in inspected {
            if let Some((_, ws_path)) = ok_opt {
                if !out.contains_key(ws_path) {
                    if let Some(cid) = self.resolve_bound_chat_for_ws(&ws_binding_key(Some(ws_path))) {
                        out.insert(ws_path.clone(), cid);
                    }
                }
            }
        }
        out
    }

    fn execute_patch_with_backup(
        &self,
        prepared: crate::patch::PreparedPatch,
    ) -> anyhow::Result<String> {
        let _tx_guard = self.core.tx_lock.lock().unwrap_or_else(|e| e.into_inner());
        let ws_path = prepared.primary_workspace.clone();
        let bound_chat_id = self.resolve_bound_chat_for_ws(&ws_binding_key(Some(&ws_path)));
        let active_turn_id = match bound_chat_id {
            Some(cid) => match self.core.db.get_active_turn_id_for_session(cid)? {
                Some(tid) => Some(tid),
                None => self.core.db.get_active_turn_id_for_workspace(Some(&ws_path))?,
            },
            None => self.core.db.get_active_turn_id_for_workspace(Some(&ws_path))?,
        };
        let norm_key = |p: &std::path::Path| -> String {
            let s = p.to_string_lossy().replace('\\', "/");
            #[cfg(windows)]
            {
                s.to_lowercase()
            }
            #[cfg(not(windows))]
            {
                s
            }
        };
        let mut expected_after_map: HashMap<String, Option<String>> = HashMap::new();
        let mut touched_paths_for_turn: Vec<String> = Vec::new();
        for op in &prepared.ops {
            match op {
                crate::patch::ResolvedPatchOp::Write {
                    target,
                    new_content,
                    ..
                } => {
                    expected_after_map.insert(
                        norm_key(target),
                        Some(crate::snapshots::sha256_hex(new_content.as_bytes())),
                    );
                    touched_paths_for_turn.push(target.to_string_lossy().to_string());
                }
                crate::patch::ResolvedPatchOp::MoveAndWrite {
                    from,
                    to,
                    new_content,
                } => {
                    let from_k = norm_key(from);
                    let to_k = norm_key(to);
                    if from_k != to_k {
                        expected_after_map.insert(from_k, None);
                        touched_paths_for_turn.push(from.to_string_lossy().to_string());
                    }
                    expected_after_map.insert(
                        to_k,
                        Some(crate::snapshots::sha256_hex(new_content.as_bytes())),
                    );
                    touched_paths_for_turn.push(to.to_string_lossy().to_string());
                }
                crate::patch::ResolvedPatchOp::Delete { target } => {
                    expected_after_map.insert(norm_key(target), None);
                    touched_paths_for_turn.push(target.to_string_lossy().to_string());
                }
            }
        }

        if let Some(turn_id) = active_turn_id {
            for (file_path, existed, old_content) in capture_patch_backups(&prepared)? {
                self.core.db.save_turn_file_backup_once(
                    turn_id,
                    &file_path,
                    existed,
                    old_content.as_deref(),
                )?;
            }
        }
        let snap_entries = crate::patch::snapshot_entries_for_patch(&prepared);
        let pre_states = crate::snapshots::capture_pre_states(&snap_entries, &ws_path)?;
        let journal_entries: Vec<crate::snapshots::TxJournalEntry> = pre_states
            .iter()
            .map(|pre| {
                let k = norm_key(&pre.file_path);
                let expected_after_sha256 = expected_after_map.get(&k).cloned().unwrap_or(None);
                crate::snapshots::TxJournalEntry {
                    file_path: pre.file_path.to_string_lossy().to_string(),
                    rel_path: pre.rel_path.clone(),
                    op_kind: pre.op_kind.clone(),
                    existed_before: pre.existed_before,
                    before_sha256: pre.before_sha256.clone(),
                    before_bytes: pre.before_bytes.clone(),
                    expected_after_sha256,
                    moved_from: None,
                }
            })
            .collect();
        let tx_id = crate::snapshots::begin_tx_journal(
            &self.core.db,
            &ws_path,
            "apply_patch",
            &journal_entries,
        )?;
        let msg = match execute_prepared_patch(prepared) {
            Ok(m) => m,
            Err(e) => {
                let _ = crate::snapshots::finish_tx_journal(&self.core.db, &tx_id, "rolled_back");
                self.core.cache.bump_workspace(Some(&ws_path));
                return Err(e);
            }
        };
        if let Some(turn_id) = active_turn_id {
            for p_str in &touched_paths_for_turn {
                let k = norm_key(std::path::Path::new(p_str));
                let after_sha = expected_after_map.get(&k).and_then(|v| v.as_deref());
                let _ = self
                    .core
                    .db
                    .update_turn_file_backup_after_sha(turn_id, p_str, after_sha);
            }
        }
        let snap_res = crate::snapshots::finalize_snapshot(
            &self.core.db,
            &ws_path,
            "apply_patch",
            &format!("Patch transacional ({} arquivo(s))", snap_entries.len()),
            &pre_states,
        );
        self.core.cache.bump_workspace(Some(&ws_path));
        let snap_meta = snap_res?;
        crate::snapshots::finish_tx_journal(&self.core.db, &tx_id, "committed")?;
        Ok(format!("{msg}\nSnapshot ID: {}", snap_meta.id))
    }

    async fn ensure_session_authorized(&self, session_id: u64) -> anyhow::Result<()> {
        let st = self.core.pty.session_status(session_id).await?;
        let workspaces = self.core.list_workspaces()?;
        if workspaces.iter().any(|w| w.enabled) {
            let allowed = st.workspace_key.as_deref().map_or(true, |s_ws| {
                workspaces.iter().filter(|w| w.enabled).any(|w| {
                    let wk = crate::db::normalize_workspace_key(&w.path);
                    s_ws == wk || s_ws.starts_with(&format!("{wk}/"))
                })
            });
            if !allowed {
                return Err(anyhow::anyhow!(
                    "Sessao #{session_id} pertence a um workspace nao autorizado/desativado ({}).",
                    st.workdir
                ));
            }
        }
        Ok(())
    }

    async fn run_process_manage(&self, params: &ProcessManageParams) -> anyhow::Result<CallToolResult> {
        let action = params.action.trim().to_ascii_lowercase();
        match action.as_str() {
            "kill" => {
                let sid = params
                    .session_id
                    .ok_or_else(|| anyhow::anyhow!("Informe 'session_id' para kill."))?;
                self.ensure_session_authorized(sid).await?;
                self.run_kill_session(sid).await
            }
            "cleanup_orphans" => {
                let ws_filter = match params.workspace.as_deref() {
                    Some(raw) if !raw.trim().is_empty() => {
                        let workspaces = self.core.list_workspaces()?;
                        let (resolved, _) = resolve_in_workspaces(&workspaces, Some(raw), false)?;
                        Some(crate::db::normalize_workspace_key(&resolved.to_string_lossy()))
                    }
                    _ => None,
                };
                let cleaned = self
                    .core
                    .pty
                    .cleanup_orphans_for_workspace(ws_filter.as_deref())
                    .await;
                let live_ids: std::collections::HashSet<u64> = self
                    .core
                    .pty
                    .list_processes()
                    .await
                    .into_iter()
                    .filter(|p| p.alive)
                    .map(|p| p.session_id)
                    .collect();
                if let Ok(mut sbuf) = self.stdin_buffers.lock() {
                    sbuf.retain(|id, _| live_ids.contains(id));
                }
                self.core.cache.bump_workspace(None);
                Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                    "Limpeza concluida: {cleaned} sessao(oes) orfa(s)/encerrada(s) removida(s)."
                ))]))
            }
            other => Err(anyhow::anyhow!("Acao process_manage invalida: '{other}'")),
        }
    }

    async fn execute_deferred(&self, action: DeferredAction) -> anyhow::Result<CallToolResult> {
        match action {
            DeferredAction::ExecCommand {
                params,
                resolved_workdir,
            } => {
                let workspaces = self.core.list_workspaces()?;
                let (workdir, _) =
                    resolve_in_workspaces(&workspaces, Some(&resolved_workdir), false)?;
                if !workdir.is_dir() {
                    return Err(anyhow::anyhow!(
                        "workdir nao e mais um diretorio valido: {}",
                        workdir.display()
                    ));
                }
                self.run_exec_command(&params, &workdir).await
            }
            DeferredAction::WriteStdin { params } => self.run_write_stdin(&params).await,
            DeferredAction::ApplyPatch {
                params,
                expected_before_hashes,
                ..
            } => {
                for (path_str, expected_sha) in &expected_before_hashes {
                    let current_sha = crate::snapshots::hash_file_if_exists(std::path::Path::new(path_str))?;
                    if &current_sha != expected_sha {
                        return Err(anyhow::anyhow!(
                            "Conflito de transacao (TOCTOU): '{path_str}' foi modificado externamente enquanto aguardava aprovacao. Releia o arquivo e gere o patch novamente."
                        ));
                    }
                }
                let workspaces = self.core.list_workspaces()?;
                let prepared = prepare_patch(&workspaces, &params.input)?;
                let msg = self.execute_patch_with_backup(prepared)?;
                Ok(CallToolResult::success(vec![ContentBlock::text(msg)]))
            }
            DeferredAction::ReadFile { params } => {
                let paths = collect_read_paths(&params);
                if paths.is_empty() {
                    return Err(anyhow::anyhow!(
                        "Informe 'path' ou 'paths' com ao menos um caminho de arquivo."
                    ));
                }
                let workspaces = self.core.list_workspaces()?;
                let (inspected, _) = inspect_read_batch_with_cache(&self.core.cache, &workspaces, &paths)?;
                let chat_map = self.snapshot_chat_bindings_for_batch(&inspected);
                let blocks = execute_read_batch_with_cache(&self.core.cache, &inspected, &params, &chat_map)?;
                Ok(CallToolResult::success(blocks))
            }
            DeferredAction::ViewImage { params } => self.run_view_image(&params),
            DeferredAction::BrowserInspect { params } => self.run_browser_inspect(&params).await,
            DeferredAction::ComputerUse { params } => {
                if self.core.desktop.is_aborted() {
                    return Err(anyhow::anyhow!(
                        "EXECUCAO INTERROMPIDA PELO USUARIO (tecla Esc)."
                    ));
                }
                self.run_computer_use(&params).await
            }
            DeferredAction::RobloxCallTool { params } => self.run_roblox_call_tool(&params).await,
            DeferredAction::ProcessManage { params } => self.run_process_manage(&params).await,
        }
    }

    async fn run_exec_command(
        &self,
        params: &ExecCommandParams,
        workdir: &std::path::Path,
    ) -> anyhow::Result<CallToolResult> {
        let max_chars = params.max_output_tokens.unwrap_or(8_000).saturating_mul(4);
        let res = self
            .core
            .pty
            .exec_command(
                &params.cmd,
                workdir,
                params.tty.unwrap_or(false),
                params.yield_time_ms.unwrap_or(10_000),
                params.shell.as_deref(),
                max_chars,
            )
            .await?;
        self.core.cache.bump_workspace(None);

        let status_line = if res.alive {
            format!(
                "session_id: {} (EM EXECUCAO — use write_stdin para interagir/ler mais ou process_manage(action='kill') para encerrar)",
                res.session_id
            )
        } else {
            format!(
                "session_id: {} | exit_code: {}",
                res.session_id,
                res.exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "desconhecido".to_string())
            )
        };
        let body = if res.output.is_empty() {
            "(sem saida)".to_string()
        } else {
            res.output
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "{status_line}\n\n{body}"
        ))]))
    }

    async fn run_write_stdin(&self, params: &WriteStdinParams) -> anyhow::Result<CallToolResult> {
        let max_chars = params.max_output_tokens.unwrap_or(8_000).saturating_mul(4);
        let res = self
            .core
            .pty
            .write_stdin(
                params.session_id,
                params.chars.as_deref().unwrap_or(""),
                params.yield_time_ms.unwrap_or(1_500),
                max_chars,
            )
            .await?;
        if !res.alive || params.chars.as_deref().is_some_and(|c| !c.is_empty()) {
            self.core.cache.bump_workspace(None);
        }
        if !res.alive {
            if let Ok(mut map) = self.stdin_buffers.lock() {
                map.remove(&params.session_id);
            }
        }

        let status_line = if res.alive {
            format!("session_id: {} (EM EXECUCAO)", res.session_id)
        } else {
            format!(
                "session_id: {} | exit_code: {}",
                res.session_id,
                res.exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "desconhecido".to_string())
            )
        };
        let body = if res.output.is_empty() {
            "(sem nova saida)".to_string()
        } else {
            res.output
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "{status_line}\n\n{body}"
        ))]))
    }

    async fn run_kill_session(&self, session_id: u64) -> anyhow::Result<CallToolResult> {
        if let Ok(mut map) = self.stdin_buffers.lock() {
            map.remove(&session_id);
        }
        self.core.pty.kill_session(session_id).await?;
        self.core.cache.bump_workspace(None);
        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Sessao #{session_id} encerrada."
        ))]))
    }

    fn run_view_image(&self, params: &ViewImageParams) -> anyhow::Result<CallToolResult> {
        let workspaces = self.core.list_workspaces()?;
        let img = read_image_asset(&workspaces, &params.path, params.max_bytes)?;
        Ok(CallToolResult::success(vec![
            ContentBlock::text(format!(
                "Imagem carregada: {} ({}, {} bytes)",
                img.resolved_display, img.mime_type, img.bytes_len
            )),
            ContentBlock::image(img.base64_data, img.mime_type),
        ]))
    }

    async fn run_browser_inspect(
        &self,
        params: &BrowserInspectParams,
    ) -> anyhow::Result<CallToolResult> {
        let include_image = params.include_image.unwrap_or(true);
        let save_preview = params.save_preview.unwrap_or(false);
        let actions = params.actions.as_deref().unwrap_or(&[]);
        let opts = crate::browser_tool::BrowserInspectOptions {
            wait_ms: params.wait_ms.unwrap_or(450),
            width: params.width.unwrap_or(1280),
            height: params.height.unwrap_or(800),
            include_image,
            save_preview,
            device_scale_factor: params.device_scale_factor.unwrap_or(1.0),
            full_page: params.full_page.unwrap_or(false),
            mobile: params.mobile,
            reset_session: params.reset_session.unwrap_or(false),
        };
        let insp = crate::browser_tool::global_browser_pool()
            .inspect_with_options(&params.url, &opts, actions, params.session_id.as_deref())
            .await?;

        let preview_line = if !insp.png_bytes.is_empty() {
            let (preview_token, shot_id) = self
                .core
                .previews
                .insert_png(insp.png_bytes.clone())
                .await?;
            let tunnel_state = self.core.tunnel.get_state().await;
            let preview_url = tunnel_state
                .public_base_url
                .map(|base| format!("{base}/preview/{preview_token}/{shot_id}"))
                .unwrap_or_else(|| {
                    format!(
                        "http://127.0.0.1:{}/preview/{preview_token}/{shot_id}",
                        self.core.mcp_port
                    )
                });
            format!("Screenshot URL: {preview_url}")
        } else {
            "Screenshot URL: (omitida porque include_image=false)".to_string()
        };

        let errors_block = if insp.console_errors.is_empty() {
            "Nenhum erro de console/JS capturado.".to_string()
        } else {
            insp.console_errors.join("\n")
        };

        let network_block = if insp.network_errors.is_empty() {
            String::new()
        } else {
            format!(
                "\n\n--- Erros de rede HTTP: ---\n{}",
                insp.network_errors.join("\n")
            )
        };

        let actions_block = if insp.action_logs.is_empty() {
            String::new()
        } else {
            format!("\n\n--- Acoes Executadas ---\n{}", insp.action_logs.join("\n"))
        };

        let recovered_note = if insp.recovered {
            "\nBrowser Pool: sessao recuperada automaticamente apos reinicio."
        } else {
            ""
        };

        let report = format!(
            "URL: {}\nTitulo: {}\n{}{}{}\n\n--- Erros de Console/JS ---\n{}{}\n\n--- Elementos Interativos ---\n{}\n\n--- Texto Visivel ---\n{}",
            insp.final_url,
            insp.title,
            preview_line,
            recovered_note,
            actions_block,
            errors_block,
            network_block,
            insp.interactive_summary,
            insp.visible_text
        );

        let mut blocks = vec![ContentBlock::text(report)];
        if include_image && !insp.png_bytes.is_empty() {
            blocks.push(ContentBlock::image(
                STANDARD.encode(&insp.png_bytes),
                "image/png",
            ));
        }

        Ok(CallToolResult::success(blocks))
    }

    async fn run_computer_use(
        &self,
        params: &ComputerUseParams,
    ) -> anyhow::Result<CallToolResult> {
        let action_label = match params
            .window_query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(target) => format!("{} ({target})", params.action),
            None => params.action.clone(),
        };
        let include_image = params.include_image.unwrap_or(true);
        let default_capture = |act: &str| -> bool {
            !matches!(act.trim().to_ascii_lowercase().as_str(), "list_windows" | "windows")
                && include_image
        };

        let guard = self.core.desktop.begin_action(&action_label)?;
        let (outcome, step_notes) = if let Some(batch) = params.actions.as_deref().filter(|b| !b.is_empty()) {
            let final_capture = params
                .capture_after
                .unwrap_or_else(|| batch.last().is_some_and(|s| default_capture(&s.action)));
            let mut logs = Vec::with_capacity(batch.len());
            let mut last_outcome = None;
            for (idx, step) in batch.iter().take(25).enumerate() {
                let is_last = idx + 1 == batch.len().min(25);
                let out = run_computer_use_action_with_abort(
                    DesktopActionRequest {
                        action: step.action.clone(),
                        x: step.x,
                        y: step.y,
                        end_x: step.end_x,
                        end_y: step.end_y,
                        button: step.button.clone(),
                        click_count: step.click_count,
                        delta_x: step.delta_x,
                        delta_y: step.delta_y,
                        text: step.text.clone(),
                        keys: step.keys.clone(),
                        window_query: step.window_query.clone().or_else(|| params.window_query.clone()),
                        hwnd: step.hwnd.or(params.hwnd),
                        region: step.region.clone().or_else(|| params.region.clone()),
                        wait_ms: step.wait_ms,
                        capture_after: is_last && final_capture,
                        window_relative: step
                            .window_relative
                            .unwrap_or(params.window_relative.unwrap_or(false)),
                    },
                    Some(self.core.desktop.abort_signal()),
                )
                .await?;
                logs.push(format!("{}. [{}] {}", idx + 1, out.action, out.message));
                last_outcome = Some(out);
            }
            (
                last_outcome.ok_or_else(|| anyhow::anyhow!("Lote de acoes computer_use vazio."))?,
                Some(logs),
            )
        } else {
            let capture_after = params
                .capture_after
                .unwrap_or_else(|| default_capture(&params.action));
            let out = run_computer_use_action_with_abort(
                DesktopActionRequest {
                    action: params.action.clone(),
                    x: params.x,
                    y: params.y,
                    end_x: params.end_x,
                    end_y: params.end_y,
                    button: params.button.clone(),
                    click_count: params.click_count,
                    delta_x: params.delta_x,
                    delta_y: params.delta_y,
                    text: params.text.clone(),
                    keys: params.keys.clone(),
                    window_query: params.window_query.clone(),
                    hwnd: params.hwnd,
                    region: params.region.clone(),
                    wait_ms: params.wait_ms,
                    capture_after,
                    window_relative: params.window_relative.unwrap_or(false),
                },
                Some(self.core.desktop.abort_signal()),
            )
            .await?;
            (out, None)
        };
        guard.complete();

        let mut preview_url_line = String::new();
        let mut blocks = Vec::new();
        let mut png_base64: Option<String> = None;

        if let Some(bytes) = outcome.png_bytes.as_ref() {
            let (preview_token, shot_id) = self.core.previews.insert_png(bytes.clone()).await?;
            let tunnel_state = self.core.tunnel.get_state().await;
            let preview_url = tunnel_state
                .public_base_url
                .map(|base| format!("{base}/preview/{preview_token}/{shot_id}"))
                .unwrap_or_else(|| {
                    format!(
                        "http://127.0.0.1:{}/preview/{preview_token}/{shot_id}",
                        self.core.mcp_port
                    )
                });
            preview_url_line = format!(
                "\nScreenshot URL: {preview_url} ({}x{})",
                outcome.captured_width.unwrap_or(0),
                outcome.captured_height.unwrap_or(0)
            );
            if include_image {
                png_base64 = Some(STANDARD.encode(bytes));
            }
        }

        let windows_block = if outcome.windows.is_empty() {
            String::new()
        } else {
            let formatted = outcome
                .windows
                .iter()
                .map(|w| {
                    let fg = if w.foreground { " [ATIVA]" } else { "" };
                    let min = if w.minimized { " [MINIMIZADA]" } else { "" };
                    format!(
                        "- hwnd={} | '{}' | pos=({}, {}) tam={}x{}{}{}",
                        w.hwnd, w.title, w.x, w.y, w.width, w.height, fg, min
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("\n\n--- Janelas Abertas ---\n{formatted}")
        };

        let monitors_line = if outcome.monitors.is_empty() {
            String::new()
        } else {
            let ms: Vec<String> = outcome
                .monitors
                .iter()
                .map(|m| {
                    format!(
                        "{}{} {}x{}@({},{}) {}%",
                        m.name,
                        if m.primary { "*" } else { "" },
                        m.width,
                        m.height,
                        m.x,
                        m.y,
                        (m.scale_factor * 100.0).round() as u32
                    )
                })
                .collect();
            format!("\nMonitores: {}", ms.join(" | "))
        };
        let batch_block = match step_notes {
            Some(notes) => format!("\n--- Lote ({} passos) ---\n{}", notes.len(), notes.join("\n")),
            None => String::new(),
        };

        let report = format!(
            "Acao: {}\nResultado: {}\nTela virtual: {}x{} (origem {}, {}) | remote={}{}\nCursor: ({}, {})\nJanela ativa: {}{}{}{}",
            outcome.action,
            outcome.message,
            outcome.screen_width,
            outcome.screen_height,
            outcome.virtual_left,
            outcome.virtual_top,
            outcome.remote_session,
            monitors_line,
            outcome.cursor_x,
            outcome.cursor_y,
            outcome.foreground_window.as_deref().unwrap_or("(nenhuma)"),
            preview_url_line,
            batch_block,
            windows_block
        );

        blocks.push(ContentBlock::text(report));
        if let Some(b64) = png_base64 {
            blocks.push(ContentBlock::image(b64, "image/png"));
        }
        Ok(CallToolResult::success(blocks))
    }

    async fn run_roblox_call_tool(
        &self,
        params: &RobloxCallToolParams,
    ) -> anyhow::Result<CallToolResult> {
        let args = params
            .arguments
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        let out = self.core.roblox.call_tool(&params.tool_name, args).await?;
        let mut blocks = vec![ContentBlock::text(out.text)];
        for img in out.images {
            blocks.push(ContentBlock::image(img.data, img.mime_type));
        }
        if out.is_error {
            Ok(CallToolResult::error(blocks))
        } else {
            Ok(CallToolResult::success(blocks))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_audited(
        &self,
        tool_name: &str,
        workspace_path: Option<&str>,
        summary: &str,
        risk: RiskLevel,
        decision: &str,
        started: Instant,
        req_preview: &str,
        res: anyhow::Result<CallToolResult>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let elapsed = started.elapsed().as_millis() as i64;
        let live_tok = self.core.db.capability_token().unwrap_or_default();
        let secrets = [live_tok.as_str()];
        let safe_req_preview = redact_secrets_in_text(req_preview, &secrets);
        match res {
            Ok(call_res) => {
                let preview = if (tool_name == "read_file" || tool_name == "apply_patch" || tool_name == "snapshot_manage")
                    && risk == RiskLevel::High
                {
                    "(conteudo sensivel omitido do historico)".to_string()
                } else {
                    let raw_prev = call_res
                        .content
                        .first()
                        .and_then(|c| c.as_text())
                        .map(|t| t.text.clone())
                        .unwrap_or_else(|| "(conteudo binario/imagem)".to_string());
                    redact_secrets_in_text(&raw_prev, &secrets)
                };
                let is_ok = call_res.is_error != Some(true);
                let status = if is_ok { "ok" } else { "error" };
                self.core.diagnostics.record_tool_call(
                    tool_name,
                    elapsed.max(0) as u64,
                    is_ok,
                    if is_ok { None } else { Some(&preview) },
                );
                let _ = self.core.db.record_audit(
                    tool_name,
                    workspace_path,
                    summary,
                    risk.as_str(),
                    decision,
                    status,
                    elapsed,
                    &safe_req_preview,
                    &preview,
                );
                self.core.notify_ui();
                Ok(call_res)
            }
            Err(e) => {
                let msg = redact_secrets_in_text(&e.to_string(), &secrets);
                self.core.diagnostics.record_tool_call(
                    tool_name,
                    elapsed.max(0) as u64,
                    false,
                    Some(&msg),
                );
                let _ = self.core.db.record_audit(
                    tool_name,
                    workspace_path,
                    summary,
                    risk.as_str(),
                    decision,
                    "error",
                    elapsed,
                    &safe_req_preview,
                    &msg,
                );
                self.core.notify_ui();
                Ok(tool_err(msg))
            }
        }
    }

    fn early_tool_err(
        &self,
        tool_name: &str,
        started: Instant,
        code: &str,
        msg: &str,
        hint: Option<&str>,
    ) -> CallToolResult {
        let elapsed = started.elapsed().as_millis() as u64;
        self.core
            .diagnostics
            .record_tool_call(tool_name, elapsed, false, Some(msg));
        tool_err_structured(code, msg, hint)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for GptCodeMcpServer {
    fn get_info(&self) -> ServerConfig {
        let all_workspaces = self.core.list_workspaces().unwrap_or_default();
        let active_agents_md = active_workspace(&all_workspaces)
            .and_then(|w| self.core.cache.load_workspace_agents_md(&w.path));

        let workspaces = all_workspaces
            .into_iter()
            .filter(|w| w.enabled)
            .map(|w| {
                let marker = if w.is_active { " (ativa)" } else { "" };
                format!("- {}{}: {}", w.name, marker, w.path)
            })
            .collect::<Vec<_>>();

        let ws_desc = if workspaces.is_empty() {
            "Nenhuma pasta autorizada ainda. Peca ao usuario para selecionar uma pasta no app ChatGPT Code.".to_string()
        } else {
            workspaces.join("\n")
        };

        let agents_section = match active_agents_md {
            Some(doc) => format!("\n\nInstrucoes do repositorio ativo (AGENTS.md):\n{doc}"),
            None => String::new(),
        };

        let instructions = format!(
            "ChatGPT Code (extensao local Windows MCP no estilo Codex).\n\
            Pastas autorizadas neste PC:\n{ws_desc}\n\n\
            Regras de uso:\n\
            - Cada chat no ChatGPT Web corresponde a UMA unica entrada na sidebar esquerda e UMA timeline isolada:\n\
              1) Na 1a mensagem de uma conversa nova (ou ao comecar em outra pasta/repositorio), chame start_chat(title='<2 a 5 palavras para sidebar>', message='<resumo completo do pedido do usuario para a timeline>') e guarde o chat_id retornado. Nunca passe no campo `message` o mesmo texto curto do `title`.\n\
              2) Nas mensagens seguintes DENTRO DA MESMA conversa e MESMA pasta no ChatGPT Web, NUNCA crie outro chat com start_chat — chame start_turn(chat_id=<id>, message='<novo pedido do usuario>'). O historico fica salvo separado por pasta.\n\
              3) Ao concluir cada resposta, chame finish_turn(chat_id=<id>, summary='<resumo em Markdown escaneavel: intro curta, ### secao se houver topicos, listas - com sub-itens, **negrito** e `arquivo/simbolo` em crases; evite texto corrido sem formatacao>').\n\
            - Eficiencia de contexto e ida/volta:\n\
              * Em grep_files, combine varios termos numa unica busca usando regex `|` (ex: \"termoA|termoB\") em vez de chamadas separadas.\n\
              * Em read_file, passe `paths: [\"a.ts:1-40\", \"b.ts:50-90\", ...]` para ler varios arquivos ou fatias em lote em 1 round-trip.\n\
            - Use list_dir, find_files, grep_files, read_file e view_image para explorar o workspace (e `exec_command` para comandos Git, build, lint e testes).\n\
            - Use a ferramenta nativa `apply_patch` (*** Begin Patch ... *** End Patch) para editar/criar/mover/remover arquivos com snapshot automatico e verificacao transacional SHA-256; nunca execute `apply_patch` nem patches inline dentro de `exec_command`.\n\
            - Use `process_manage` (list, status, logs, kill, cleanup_orphans) para acompanhar sessoes, ler logs paginados e encerrar arvores de processos.\n\
            - Regras Windows em exec_command (e write_stdin quando a sessao continuar aberta):\n\
              * Use `-LiteralPath` em PowerShell (Test-Path/Get-Content/Remove-Item/Move-Item) para caminhos com colchetes ou espacos.\n\
              * Passe `-WindowStyle Hidden` em `Start-Process` ao iniciar helpers/servidores em segundo plano.\n\
              * Nunca misture enumeracao PowerShell com `cmd /c` para exclusoes ou movimentacoes.\n\
            - Use browser_inspect para abrir e interagir com apps web via Edge headless (click, fill, type, scroll, eval, screenshot).\n\
            - Use computer_use para inspecionar e interagir com aplicativos e interfaces graficas do Windows (screenshot, list_windows, focus_window, click, move, drag, scroll, type, keypress).\n\
            - Use roblox_list_tools (opcionalmente com `query` ou `tool_name` para ver o schema) e roblox_call_tool para criar/editar cenas, scripts Luau, modelos 3D, materiais e testar no Roblox Studio via MCP oficial.\n\
            - Se uma ferramenta retornar PENDING_APPROVAL #<id>, avise o usuario para clicar em Aprovar no app ChatGPT Code e chame check_approval(approval_id=<id>).{agents_section}"
        );

        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("chatgpt-code", env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions)
    }
}

fn tool_err(msg: String) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(msg)])
}

fn tool_err_structured(code: &str, message: impl AsRef<str>, hint: Option<&str>) -> CallToolResult {
    let payload = serde_json::json!({
        "error": {
            "code": code,
            "message": message.as_ref(),
            "hint": hint,
        }
    });
    CallToolResult::error(vec![ContentBlock::text(
        serde_json::to_string(&payload).unwrap_or_else(|_| message.as_ref().to_string()),
    )])
}

fn postprocess_grep_output(text: &str, files_only: bool, offset: usize, limit: usize) -> String {
    if text.starts_with("Nenhuma ocorrencia") {
        return text.to_string();
    }
    let (body, note) = if let Some(idx) = text.rfind("\n[nota:") {
        (&text[..idx], Some(&text[idx + 1..]))
    } else {
        (text, None)
    };
    let effective_limit = limit.clamp(1, 300);

    if files_only {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        let mut index_by_file: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for line in body.lines().filter(|l| !l.trim().is_empty()) {
            if let Some(colon1) = line.find(':') {
                let rel = &line[..colon1];
                if let Some(&pos) = index_by_file.get(rel) {
                    counts[pos].1 += 1;
                } else {
                    index_by_file.insert(rel, counts.len());
                    counts.push((rel, 1));
                }
            }
        }
        let total_files = counts.len();
        if total_files == 0 {
            return text.to_string();
        }
        let page: Vec<String> = counts
            .into_iter()
            .skip(offset)
            .take(effective_limit)
            .map(|(rel, n)| format!("{rel} ({n} ocorrencia(s))"))
            .collect();
        let returned = page.len();
        let truncated = offset.saturating_add(returned) < total_files;
        let mut out = if page.is_empty() {
            format!(
                "[files_only=true, offset={offset}, returned=0, total_files={total_files}, truncated=false]\n(nenhuma ocorrencia neste offset)"
            )
        } else {
            format!(
                "[files_only=true, offset={offset}, returned={returned}, total_files={total_files}, truncated={truncated}]\n{}",
                page.join("\n")
            )
        };
        if let Some(n) = note {
            out.push('\n');
            out.push_str(n);
        }
        return out;
    }

    if offset > 0 {
        let lines: Vec<&str> = body.lines().filter(|l| !l.trim().is_empty()).collect();
        let total = lines.len();
        let page: Vec<&str> = lines.into_iter().skip(offset).take(effective_limit).collect();
        let returned = page.len();
        let truncated = offset.saturating_add(returned) < total;
        let mut out = if page.is_empty() {
            format!(
                "[offset={offset}, returned=0, total_matches={total}, truncated=false]\n(nenhuma ocorrencia neste offset)"
            )
        } else {
            format!(
                "[offset={offset}, returned={returned}, total_matches={total}, truncated={truncated}]\n{}",
                page.join("\n")
            )
        };
        if let Some(n) = note {
            out.push('\n');
            out.push_str(n);
        }
        return out;
    }

    text.to_string()
}

pub fn build_http_router(core: Arc<AppCore>, cancel: CancellationToken) -> Router {
    let mcp_core = Arc::clone(&core);
    let mcp_service = StreamableHttpService::new(
        move || Ok(GptCodeMcpServer::new(Arc::clone(&mcp_core))),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .disable_allowed_hosts()
            .with_json_response(true)
            .with_legacy_session_mode(true)
            .with_cancellation_token(cancel.child_token()),
    );

    Router::new()
        .route_service("/mcp", mcp_service.clone())
        .nest_service("/mcp/{token}", mcp_service)
        .route("/preview/{token}/{id}", get(serve_preview))
        .fallback(not_found_handler)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&core),
            guard_mcp_requests,
        ))
        .with_state(core)
}

#[allow(dead_code)]
pub async fn start_http_server(
    core: Arc<AppCore>,
    port: u16,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    let addr = format!("127.0.0.1:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    start_http_server_with_listener(core, listener, cancel).await
}

pub async fn start_http_server_with_listener(
    core: Arc<AppCore>,
    listener: tokio::net::TcpListener,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    let addr = listener.local_addr()?;
    let router = build_http_router(core, cancel.clone());
    tracing::info!("Servidor MCP local ouvindo em http://{addr}");
    axum::serve(listener, router)
        .with_graceful_shutdown(cancel.cancelled_owned())
        .await?;
    Ok(())
}

async fn not_found_handler() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, "Not found")
}

async fn serve_preview(
    State(core): State<Arc<AppCore>>,
    AxumPath((token, id)): AxumPath<(String, String)>,
) -> Response {
    match core.previews.get(&token, &id).await {
        Some(bytes) => (
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, "no-store, private"),
                (header::REFERRER_POLICY, "no-referrer"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn guard_mcp_requests(
    State(core): State<Arc<AppCore>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let tunnel_state = core.tunnel.get_state().await;
    let active_tunnel_host = tunnel_state
        .public_base_url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));

    if !is_allowed_host(req.headers(), active_tunnel_host.as_deref()) {
        return (StatusCode::FORBIDDEN, "Host header nao permitido").into_response();
    }

    if !is_allowed_origin(req.headers(), active_tunnel_host.as_deref()) {
        return (StatusCode::FORBIDDEN, "Origin header nao permitido").into_response();
    }

    let Ok((expected_token, armed)) = core.auth_state() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let path = req.uri().path();
    if let Some(rest) = path.strip_prefix("/preview/") {
        let mut parts = rest.split('/');
        let Some(provided_token) = parts.next().filter(|s| !s.is_empty()) else {
            return (StatusCode::NOT_FOUND, "Not found").into_response();
        };
        let Some(shot_id) = parts.next().filter(|s| !s.is_empty()) else {
            return (StatusCode::NOT_FOUND, "Not found").into_response();
        };
        if !core.previews.has_valid_preview(provided_token, shot_id).await {
            return (StatusCode::NOT_FOUND, "Not found").into_response();
        }
        if !armed {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "ChatGPT Code esta pausado pelo usuario no desktop.",
            )
                .into_response();
        }
        return next.run(req).await;
    }

    let path_token = path
        .strip_prefix("/mcp/")
        .and_then(|rest| rest.split('/').next())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let bearer_token = if path == "/mcp" || path.starts_with("/mcp/") {
        req.headers()
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|v| {
                let mut parts = v.splitn(2, ' ');
                let scheme = parts.next()?.trim();
                let tok = parts.next()?.trim();
                if scheme.eq_ignore_ascii_case("bearer") && !tok.is_empty() {
                    Some(tok.to_string())
                } else {
                    None
                }
            })
    } else {
        None
    };

    let Some(provided_token) = path_token.or(bearer_token) else {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    };

    if !constant_time_eq(provided_token.as_bytes(), expected_token.as_bytes()) {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    }

    if !armed {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"jsonrpc":"2.0","error":{"code":-32000,"message":"ChatGPT Code esta pausado pelo usuario no desktop."},"id":null}"#,
        )
            .into_response();
    }

    next.run(req).await
}

fn is_allowed_host(headers: &HeaderMap, active_tunnel_host: Option<&str>) -> bool {
    let Some(raw) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }

    let host_only = if let Some(after_bracket) = trimmed.strip_prefix('[') {
        let Some((ipv6, rest)) = after_bracket.split_once(']') else {
            return false;
        };
        if !rest.is_empty() {
            let Some(port_str) = rest.strip_prefix(':') else {
                return false;
            };
            if port_str.parse::<u16>().is_err() {
                return false;
            }
        }
        ipv6.to_ascii_lowercase()
    } else if let Some((h, port_str)) = trimmed.split_once(':') {
        if port_str.parse::<u16>().is_err() {
            return false;
        }
        h.to_ascii_lowercase()
    } else {
        trimmed.to_ascii_lowercase()
    };

    if host_only == "127.0.0.1" || host_only == "localhost" || host_only == "::1" {
        return true;
    }

    if let Some(sub) = host_only.strip_suffix(".trycloudflare.com") {
        let valid_label = !sub.is_empty()
            && !sub.starts_with('-')
            && !sub.ends_with('-')
            && sub.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !valid_label {
            return false;
        }
        if let Some(expected_tunnel) = active_tunnel_host {
            return host_only == expected_tunnel;
        }
        return false;
    }

    false
}

fn is_allowed_origin(headers: &HeaderMap, active_tunnel_host: Option<&str>) -> bool {
    let Some(raw) = headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) else {
        return true;
    };
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]")
        || (parsed.scheme() == "https"
            && (host == "chatgpt.com"
                || host == "chat.openai.com"
                || host.ends_with(".chatgpt.com")
                || host.ends_with(".openai.com")))
    {
        return true;
    }
    active_tunnel_host.is_some_and(|t| parsed.scheme() == "https" && host == t)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use crate::browser_tool::PreviewStore;
    use crate::db::Database;
    use crate::pty_manager::PtyManager;
    use crate::security::{ApprovalHub, classify_command_with_rules, clean_canonical_path};
    use crate::tunnel::TunnelManager;

    static MCP_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempGuard(PathBuf);

    impl TempGuard {
        fn new() -> Self {
            let n = MCP_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "gpt_code_mcp_{}_{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TempGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn http_post(
        addr: SocketAddr,
        path: &str,
        host: &str,
        session_id: Option<&str>,
        body: &str,
    ) -> (u16, Option<String>, String) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let session_hdr = session_id
            .map(|sid| format!("Mcp-Session-Id: {sid}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "POST {path} HTTP/1.1\r\n\
             Host: {host}\r\n\
             Content-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\n\
             {session_hdr}\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8_lossy(&raw).to_string();
        let (head, body_part) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|s| s.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        let sid = lines.find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("mcp-session-id") {
                Some(v.trim().to_string())
            } else {
                None
            }
        });
        (status, sid, body_part.to_string())
    }

    #[tokio::test]
    async fn mcp_http_guards_and_tool_roundtrip_over_quick_tunnel_host() {
        let tmp = TempGuard::new();
        let ws_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&ws_dir).unwrap();
        std::fs::write(ws_dir.join("hello.txt"), "olá mundo\n").unwrap();

        let db = Arc::new(Database::open(&tmp.0.join("state.db")).unwrap());
        let canon_ws = clean_canonical_path(&ws_dir).unwrap();
        db.add_workspace(&canon_ws.to_string_lossy(), "workspace")
            .unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let tunnel_host = "chatgpt-code-test.trycloudflare.com";
        let init_body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0.0" }
            }
        })
        .to_string();

        // 0. Tunnel stopped -> *.trycloudflare.com Host must be rejected (403)
        let (status, _, _) = http_post(addr, &valid_path, tunnel_host, None, &init_body).await;
        assert_eq!(status, 403);
        core.tunnel
            .set_test_public_base_url(Some(&format!("https://{tunnel_host}")))
            .await;

        // 1. Disallowed Host header -> 403
        let (status, _, _) = http_post(addr, &valid_path, "evil.attacker.com", None, &init_body).await;
        assert_eq!(status, 403);

        // 2. Invalid token -> 404
        let (status, _, _) = http_post(addr, "/mcp/invalid-token", tunnel_host, None, &init_body).await;
        assert_eq!(status, 404);

        // 3. Paused kill-switch -> 503
        db.set_setting("armed", "false").unwrap();
        let (status, _, body) = http_post(addr, &valid_path, tunnel_host, None, &init_body).await;
        assert_eq!(status, 503);
        assert!(body.contains("pausado"));

        // 4. Armed + valid Quick Tunnel host -> initialize, tools/list, tools/call
        db.set_setting("armed", "true").unwrap();
        let (status, sid_opt, body) =
            http_post(addr, &valid_path, tunnel_host, None, &init_body).await;
        assert_eq!(status, 200, "initialize failed: {body}");
        assert!(body.contains("chatgpt-code"), "unexpected init body: {body}");
        let sid = sid_opt.expect("missing Mcp-Session-Id header");

        let notif_body = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
        .to_string();
        let (status, _, _) =
            http_post(addr, &valid_path, tunnel_host, Some(&sid), &notif_body).await;
        assert!(status == 200 || status == 202, "unexpected notify status: {status}");

        let list_body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        })
        .to_string();
        let (status, _, body) =
            http_post(addr, &valid_path, tunnel_host, Some(&sid), &list_body).await;
        assert_eq!(status, 200, "tools/list failed: {body}");
        for expected_tool in [
            "exec_command",
            "write_stdin",
            "process_manage",
            "apply_patch",
            "read_file",
            "list_dir",
            "grep_files",
            "find_files",
            "browser_inspect",
            "computer_use",
            "roblox_list_tools",
            "roblox_call_tool",
            "start_chat",
            "start_turn",
            "finish_turn",
            "check_approval",
        ] {
            assert!(
                body.contains(expected_tool),
                "missing tool {expected_tool} in tools/list: {body}"
            );
        }

        let start_chat_body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "start_chat",
                "arguments": {
                    "title": "Teste sessao MCP"
                }
            }
        })
        .to_string();
        let (status, _, body) =
            http_post(addr, &valid_path, tunnel_host, Some(&sid), &start_chat_body).await;
        assert_eq!(status, 200, "tools/call start_chat failed: {body}");
        assert!(body.contains("Teste sessao MCP"), "unexpected start_chat output: {body}");

        let call_body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "list_dir",
                "arguments": {}
            }
        })
        .to_string();
        let (status, _, body) =
            http_post(addr, &valid_path, tunnel_host, Some(&sid), &call_body).await;
        assert_eq!(status, 200, "tools/call list_dir failed: {body}");
        assert!(body.contains("hello.txt"), "missing file in list_dir output: {body}");

        let finish_turn_body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "finish_turn",
                "arguments": {
                    "summary": "Concluido"
                }
            }
        })
        .to_string();
        let (status, _, body) =
            http_post(addr, &valid_path, tunnel_host, Some(&sid), &finish_turn_body).await;
        assert_eq!(status, 200, "tools/call finish_turn failed: {body}");
        assert!(body.contains("completed"), "unexpected finish_turn output: {body}");

        let sessions = db.list_chat_sessions(10).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "Teste sessao MCP");
        assert_eq!(sessions[0].status, "completed");
        let logs = db.list_audit_logs(10).unwrap();
        assert_eq!(logs[0].chat_session_id, Some(sessions[0].id));
        assert!(logs.iter().any(|l| l.tool_name == "list_dir" && l.summary.contains("workspace")));

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn mcp_tool_suite_covers_exec_description_search_patch_and_pty_lifecycle() {
        let tmp = TempGuard::new();
        let ws_dir = tmp.0.join("MeuProjeto");
        std::fs::create_dir_all(ws_dir.join("src")).unwrap();
        std::fs::write(ws_dir.join("src/app.ts"), "export const answer = 42;\n").unwrap();

        let db = Arc::new(Database::open(&tmp.0.join("state.db")).unwrap());
        let canon_ws = clean_canonical_path(&ws_dir).unwrap();
        db.add_workspace(&canon_ws.to_string_lossy(), "MeuProjeto").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "turbo").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "suite", "version": "1.0" } }
        }).to_string();
        let (st, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        assert_eq!(st, 200);
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let mut next_id = 2;
        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }).to_string()
        };

        for (tool, args, expect_substr) in [
            ("start_chat", serde_json::json!({"title":"Suite","message":"Testar todas"}), "chat_id"),
            ("list_dir", serde_json::json!({}), "src/"),
            ("find_files", serde_json::json!({"pattern":"*.ts"}), "src/app.ts"),
            ("grep_files", serde_json::json!({"pattern":"answer"}), "src/app.ts:1:"),
            ("read_file", serde_json::json!({"path":"src/app.ts","start_line":1,"end_line":1}), "42"),
            ("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Add File: src/new.ts\n+export const y = 1;\n*** End Patch"}), "Patch aplicado"),
            ("exec_command", serde_json::json!({"cmd":"echo ping","description":"Executar echo de teste","shell":"cmd"}), "exit_code: 0"),
            ("computer_use", serde_json::json!({"action":"list_windows","include_image":false}), "Tela virtual:"),
            ("finish_turn", serde_json::json!({"summary":"Concluido"}), "completed"),
        ] {
            next_id += 1;
            let (code, _, resp) = http_post(addr, &valid_path, host, Some(&sid), &call(tool, args, next_id)).await;
            assert_eq!(code, 200, "{tool} HTTP {code}: {resp}");
            assert!(!resp.contains("\"isError\":true"), "{tool} failed: {resp}");
            assert!(resp.contains(expect_substr), "{tool} missing '{expect_substr}' in {resp}");
        }

        let logs = db.list_audit_logs(20).unwrap();
        let list_entry = logs.iter().find(|l| l.tool_name == "list_dir").unwrap();
        assert!(!list_entry.summary.contains("pasta ativa"), "summary still used placeholder: {}", list_entry.summary);
        let exec_entry = logs.iter().find(|l| l.tool_name == "exec_command").unwrap();
        assert!(exec_entry.summary.contains("Executar echo de teste"), "missing description summary: {}", exec_entry.summary);

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn mcp_switching_workspace_in_same_mcp_session_preserves_folder_history() {
        let tmp = TempGuard::new();
        let dir_a = tmp.0.join("PastaAlpha");
        let dir_b = tmp.0.join("PastaBeta");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let db = Arc::new(Database::open(&tmp.0.join("state.db")).unwrap());
        let canon_a = clean_canonical_path(&dir_a).unwrap();
        let canon_b = clean_canonical_path(&dir_b).unwrap();
        db.add_workspace(&canon_a.to_string_lossy(), "PastaAlpha").unwrap();
        db.add_workspace(&canon_b.to_string_lossy(), "PastaBeta").unwrap();
        let wss = db.list_workspaces().unwrap();
        let ws_a = wss.iter().find(|w| w.name == "PastaAlpha").unwrap().id;
        let ws_b = wss.iter().find(|w| w.name == "PastaBeta").unwrap().id;
        db.set_active_workspace(ws_a).unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "turbo").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "multi-ws", "version": "1.0" } }
        }).to_string();
        let (st, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        assert_eq!(st, 200);
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }).to_string()
        };

        // 1) Start chat in PastaAlpha
        let (_, _, body_a) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_chat", serde_json::json!({"title":"Chat Alpha","message":"Trabalhar em Alpha"}), 2),
        ).await;
        assert!(body_a.contains("PastaAlpha"), "{body_a}");
        let chat_a_id = db.list_chat_sessions(10).unwrap()[0].id;
        let _ = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("finish_turn", serde_json::json!({"summary":"Concluido em Alpha"}), 3),
        ).await;

        // 2) Switch active workspace to PastaBeta in the SAME MCP connection & call start_chat
        db.set_active_workspace(ws_b).unwrap();
        let (_, _, body_b) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_chat", serde_json::json!({"title":"Chat Beta","message":"Iniciar trabalho em Beta"}), 4),
        ).await;
        assert!(body_b.contains("PastaBeta"), "{body_b}");
        let sessions_after_b = db.list_chat_sessions(10).unwrap();
        assert_eq!(sessions_after_b.len(), 2, "Must create separate chat in PastaBeta");

        // 3) Even if caller passes old chat_a_id via start_turn while PastaBeta is active, Chat Alpha stays in PastaAlpha
        let (_, _, _body_turn_b) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_turn", serde_json::json!({"chat_id": chat_a_id, "message":"Outro turno em Beta"}), 5),
        ).await;
        let chat_a_after = db.get_chat_session(chat_a_id).unwrap().unwrap();
        assert!(
            chat_a_after.workspace_path.as_deref().is_some_and(|p| p.contains("PastaAlpha")),
            "Chat Alpha moved out of PastaAlpha: {:?}",
            chat_a_after.workspace_path
        );

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn mcp_tool_cache_dedup_and_invalidation_end_to_end() {
        let tmp = TempGuard::new();
        let ws = tmp.0.join("CacheRepo");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        let mut big = String::new();
        for i in 1..=60 {
            big.push_str(&format!(
                "export const item_{i} = 'linha longa para testar deduplicacao segura de leitura';\n"
            ));
        }
        std::fs::write(ws.join("src/large.ts"), &big).unwrap();

        let db = Arc::new(Database::open(&tmp.0.join("state.db")).unwrap());
        let canon = clean_canonical_path(&ws).unwrap();
        db.add_workspace(&canon.to_string_lossy(), "CacheRepo").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "turbo").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "cache-suite", "version": "1.0" } }
        }).to_string();
        let (st, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        assert_eq!(st, 200);
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }).to_string()
        };

        let _ = http_post(addr, &valid_path, host, Some(&sid), &call("start_chat", serde_json::json!({"title":"Cache Test","message":"Validar cache"}), 2)).await;

        // Warm find_files index + 1st read_file
        let (_, _, f1) = http_post(addr, &valid_path, host, Some(&sid), &call("find_files", serde_json::json!({"pattern":"*.ts"}), 3)).await;
        assert!(f1.contains("src/large.ts"), "{f1}");
        let (_, _, r1) = http_post(addr, &valid_path, host, Some(&sid), &call("read_file", serde_json::json!({"path":"src/large.ts","start_line":1,"end_line":60}), 4)).await;
        assert!(r1.contains("export const item_1"), "{r1}");

        // 2nd identical read_file in same chat -> 1-strike dedup hint
        let (_, _, r2) = http_post(addr, &valid_path, host, Some(&sid), &call("read_file", serde_json::json!({"path":"src/large.ts","start_line":1,"end_line":60}), 5)).await;
        assert!(r2.contains("Arquivo inalterado desde a leitura anterior"), "{r2}");

        // 3rd call recovers automatically without getting stuck
        let (_, _, r3) = http_post(addr, &valid_path, host, Some(&sid), &call("read_file", serde_json::json!({"path":"src/large.ts","start_line":1,"end_line":60}), 6)).await;
        assert!(r3.contains("export const item_60"), "{r3}");

        // apply_patch invalidates both dir index & file cache immediately
        let (_, _, p_res) = http_post(addr, &valid_path, host, Some(&sid), &call("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Update File: src/large.ts\n@@\n-export const item_1 = 'linha longa para testar deduplicacao segura de leitura';\n+export const item_1 = 'ATUALIZADO_VIA_PATCH';\n*** Add File: src/added_cached.ts\n+export const z = 9;\n*** End Patch"}), 7)).await;
        assert!(p_res.contains("Patch aplicado"), "{p_res}");

        let (_, _, f2) = http_post(addr, &valid_path, host, Some(&sid), &call("find_files", serde_json::json!({"pattern":"*added*"}), 8)).await;
        assert!(f2.contains("src/added_cached.ts"), "find_files must see patched file: {f2}");

        let (_, _, r4) = http_post(addr, &valid_path, host, Some(&sid), &call("read_file", serde_json::json!({"path":"src/large.ts","start_line":1,"end_line":60}), 9)).await;
        assert!(r4.contains("ATUALIZADO_VIA_PATCH"), "read_file must see mutated content: {r4}");

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn mcp_codex_upgrades_integration_e2e() {
        let tmp = TempGuard::new();
        let ws = tmp.0.join("CodexRepo");
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::write(ws.join("AGENTS.md"), "Sempre rode cargo check antes de concluir.").unwrap();
        std::fs::write(ws.join("a.txt"), "linha original\n").unwrap();
        std::fs::write(ws.join("b.txt"), "needleB aqui\n").unwrap();
        std::fs::write(ws.join("c.txt"), "needleC aqui\n").unwrap();
        std::fs::write(ws.join("del.txt"), "para deletar\n").unwrap();
        std::fs::write(ws.join(".env"), "SECRET_KEY=top_secret\n").unwrap();

        let db = Arc::new(Database::open(&tmp.0.join("state.db")).unwrap());
        let canon = clean_canonical_path(&ws).unwrap();
        db.add_workspace(&canon.to_string_lossy(), "CodexRepo").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "default").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "codex-e2e", "version": "1.0" } }
        }).to_string();
        let (st, sid_opt, init_body) = http_post(addr, &valid_path, host, None, &init).await;
        assert_eq!(st, 200);
        assert!(init_body.contains("Sempre rode cargo check"), "AGENTS.md missing in get_info(): {init_body}");
        assert!(init_body.contains("-LiteralPath"), "Windows rules missing in get_info(): {init_body}");
        assert!(init_body.contains("-WindowStyle Hidden"), "Start-Process rule missing in get_info(): {init_body}");
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }).to_string()
        };

        // 1. AGENTS.override.md precedence delivered automatically on turn 1 via start_chat
        std::fs::write(ws.join("AGENTS.override.md"), "Regra override prioritaria!").unwrap();
        let (_, _, sc_resp) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_chat", serde_json::json!({"title":"Upgrade E2E","message":"Testar upgrades"}), 2),
        ).await;
        assert!(sc_resp.contains("Regra override prioritaria!"), "missing agents_md in start_chat: {sc_resp}");
        let turn_id = db.list_chat_turns(5).unwrap()[0].id;

        // 2. Batch read_file + dedup + max_bytes sharing + empty error + combined grep_files
        let (_, _, empty_read) = http_post(addr, &valid_path, host, Some(&sid), &call("read_file", serde_json::json!({}), 3)).await;
        assert!(empty_read.contains("\"isError\":true"), "empty read_file should error: {empty_read}");

        let (_, _, batch_read) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("read_file", serde_json::json!({"path":"a.txt","paths":["a.txt","b.txt","c.txt"]}), 4),
        ).await;
        assert!(batch_read.contains("linha original") && batch_read.contains("needleB") && batch_read.contains("needleC"), "{batch_read}");

        let (_, _, budget_read) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("read_file", serde_json::json!({"paths":["a.txt","b.txt","c.txt"],"max_bytes":120}), 5),
        ).await;
        assert!(budget_read.contains("limite de bytes atingido"), "shared budget should clip batch: {budget_read}");

        let (_, _, grep_multi) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("grep_files", serde_json::json!({"pattern":"needleB|needleC|linha original"}), 6),
        ).await;
        assert!(grep_multi.contains("a.txt") && grep_multi.contains("b.txt") && grep_multi.contains("c.txt"), "{grep_multi}");

        // Sensitive file in batch read triggers approval & DeferredAction::ReadFile executes batch after approval
        let approve_read_core = Arc::clone(&core);
        let approver_read = tokio::spawn(async move {
            for _ in 0..80 {
                if let Ok(pending) = approve_read_core.db.list_pending_approvals() {
                    if let Some(item) = pending.into_iter().find(|p| p.tool_name == "read_file") {
                        let _ = approve_read_core.db.resolve_approval(item.id, true);
                        approve_read_core.approvals.notify_resolution(item.id, true).await;
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        });
        let (_, _, sensitive_batch) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("read_file", serde_json::json!({"paths":["a.txt",".env"]}), 7),
        ).await;
        let _ = approver_read.await;
        assert!(sensitive_batch.contains("SECRET_KEY=top_secret") && sensitive_batch.contains("linha original"), "{sensitive_batch}");

        // 3. exec_command intercepts inline apply_patch attempts immediately
        let (_, _, intercept1) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("exec_command", serde_json::json!({"cmd":"*** Begin Patch\n*** Add File: nope.txt\n+bad\n*** End Patch"}), 8),
        ).await;
        assert!(intercept1.contains("\"isError\":true") && intercept1.contains("apply_patch"), "{intercept1}");
        assert!(!ws.join("nope.txt").exists());

        let (_, _, intercept2) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("exec_command", serde_json::json!({"cmd":"apply_patch <<'EOF'\n*** Begin Patch\n*** End Patch\nEOF"}), 9),
        ).await;
        assert!(intercept2.contains("\"isError\":true") && intercept2.contains("apply_patch"), "{intercept2}");

        // 4. prefix_rule persistent approval + compound command auto-allow in Default mode
        let approve_cmd_core = Arc::clone(&core);
        let approver_cmd = tokio::spawn(async move {
            for _ in 0..80 {
                if let Ok(pending) = approve_cmd_core.db.list_pending_approvals() {
                    if let Some(item) = pending.into_iter().find(|p| p.tool_name == "exec_command") {
                        let cmd = extract_exec_command_from_detail_json(&item.detail_json).unwrap();
                        let prefix = crate::security::extract_command_prefix(&cmd).unwrap();
                        approve_cmd_core.db.add_approved_prefix(&prefix).unwrap();
                        let _ = approve_cmd_core.db.resolve_approval(item.id, true);
                        approve_cmd_core.approvals.notify_resolution(item.id, true).await;
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        });
        let (_, _, cmd_first) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("exec_command", serde_json::json!({"cmd":"git version","shell":"cmd"}), 10),
        ).await;
        let _ = approver_cmd.await;
        assert!(cmd_first.contains("exit_code: 0"), "{cmd_first}");
        assert_eq!(core.approved_prefixes().unwrap(), vec!["git version"]);

        // Compound command with `cd sub && git version` now auto-allows with ZERO approvals!
        let (_, _, cmd_second) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("exec_command", serde_json::json!({"cmd":"cd sub && git version","shell":"cmd"}), 11),
        ).await;
        assert!(cmd_second.contains("exit_code: 0") && !cmd_second.contains("PENDING_APPROVAL"), "{cmd_second}");

        // 5. Per-turn patch backups + revert_turn_changes
        let (_, _, p1) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Update File: a.txt\n@@\n-linha original\n+v1\n*** Add File: created.txt\n+novo arquivo\n*** End Patch"}), 12),
        ).await;
        assert!(p1.contains("Patch aplicado"), "{p1}");

        // Second patch on same file in same turn must preserve original pre-turn backup!
        let (_, _, p2) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Update File: a.txt\n@@\n-v1\n+v2\n*** End Patch"}), 13),
        ).await;
        assert!(p2.contains("Patch aplicado"), "{p2}");

        // Delete patch (requires approval in Default mode -> tests DeferredAction::ApplyPatch backup!)
        let approve_del_core = Arc::clone(&core);
        let approver_del = tokio::spawn(async move {
            for _ in 0..80 {
                if let Ok(pending) = approve_del_core.db.list_pending_approvals() {
                    if let Some(item) = pending.into_iter().find(|p| p.tool_name == "apply_patch") {
                        let _ = approve_del_core.db.resolve_approval(item.id, true);
                        approve_del_core.approvals.notify_resolution(item.id, true).await;
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        });
        let (_, _, p3) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Delete File: del.txt\n*** End Patch"}), 14),
        ).await;
        let _ = approver_del.await;
        assert!(p3.contains("Patch aplicado"), "{p3}");
        assert!(!ws.join("del.txt").exists());

        let snap_before = core.snapshot().await.unwrap();
        assert!(snap_before.reversible_turn_ids.contains(&turn_id));
        assert_eq!(snap_before.approved_prefixes, vec!["git version"]);

        let _ = http_post(addr, &valid_path, host, Some(&sid), &call("finish_turn", serde_json::json!({"summary":"Feito"}), 15)).await;

        let reverted = core.revert_turn_changes(turn_id).unwrap();
        assert_eq!(reverted, 3);
        assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "linha original\n");
        assert!(!ws.join("created.txt").exists());
        assert_eq!(std::fs::read_to_string(ws.join("del.txt")).unwrap(), "para deletar\n");

        let snap_after = core.snapshot().await.unwrap();
        assert!(!snap_after.reversible_turn_ids.contains(&turn_id));
        assert!(snap_after.audit_logs.iter().any(|a| a.tool_name == "revert_turn"));

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn ab_codex_upgrades_http_benchmark() {
        let tmp = TempGuard::new();
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let real_root = manifest_dir.parent().unwrap().to_path_buf();

        let db = Arc::new(Database::open(&tmp.0.join("bench_http.db")).unwrap());
        let canon = clean_canonical_path(&real_root).unwrap();
        db.add_workspace(&canon.to_string_lossy(), "GPT Code").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "turbo").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "ab-bench", "version": "1.0" } }
        }).to_string();
        let (st, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        assert_eq!(st, 200);
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }).to_string()
        };

        let target_files = [
            "src-tauri/src/models.rs",
            "src-tauri/src/state.rs",
            "src-tauri/src/patch.rs",
            "src-tauri/src/security.rs",
        ];
        let grep_terms = ["AppSnapshot", "PreparedPatch", "ApprovalMode"];
        let rounds = 10usize;
        let mut req_id = 10i32;

        // Warm OS page cache / dir index once, then measure A vs B fairly across `rounds`.
        let _ = http_post(addr, &valid_path, host, Some(&sid), &call("list_dir", serde_json::json!({}), 2)).await;

        // Workload A: 4 separate read_file HTTP calls + 3 separate grep_files HTTP calls (with force=true to bypass 1-strike dedup across rounds)
        let mut a_read_bytes = 0usize;
        let t_a_read = Instant::now();
        for _ in 0..rounds {
            for f in &target_files {
                req_id += 1;
                let (c, _, body) = http_post(
                    addr,
                    &valid_path,
                    host,
                    Some(&sid),
                    &call("read_file", serde_json::json!({"path": f, "start_line": 1, "end_line": 120, "force": true}), req_id),
                ).await;
                assert_eq!(c, 200);
                a_read_bytes += body.len();
            }
        }
        let a_read_ms = t_a_read.elapsed().as_secs_f64() * 1000.0;

        let mut a_grep_bytes = 0usize;
        let t_a_grep = Instant::now();
        for r in 0..rounds {
            if r > 0 {
                core.cache.bump_workspace(None);
            }
            for pat in &grep_terms {
                req_id += 1;
                let (c, _, body) = http_post(
                    addr,
                    &valid_path,
                    host,
                    Some(&sid),
                    &call("grep_files", serde_json::json!({"pattern": pat, "glob": "*.rs", "limit": 200}), req_id),
                ).await;
                assert_eq!(c, 200);
                a_grep_bytes += body.len();
            }
        }
        let a_grep_ms = t_a_grep.elapsed().as_secs_f64() * 1000.0;

        // Workload B: 1 batched read_file(paths=[...]) + 1 combined grep_files("AppSnapshot|PreparedPatch|ApprovalMode")
        let mut b_read_bytes = 0usize;
        let t_b_read = Instant::now();
        for _ in 0..rounds {
            req_id += 1;
            let (c, _, body) = http_post(
                addr,
                &valid_path,
                host,
                Some(&sid),
                &call("read_file", serde_json::json!({"paths": target_files, "start_line": 1, "end_line": 120, "force": true}), req_id),
            ).await;
            assert_eq!(c, 200);
            b_read_bytes += body.len();
        }
        let b_read_ms = t_b_read.elapsed().as_secs_f64() * 1000.0;

        let mut b_grep_bytes = 0usize;
        let t_b_grep = Instant::now();
        for r in 0..rounds {
            if r > 0 {
                core.cache.bump_workspace(None);
            }
            req_id += 1;
            let (c, _, body) = http_post(
                addr,
                &valid_path,
                host,
                Some(&sid),
                &call("grep_files", serde_json::json!({"pattern": "AppSnapshot|PreparedPatch|ApprovalMode", "glob": "*.rs", "limit": 200}), req_id),
            ).await;
            assert_eq!(c, 200);
            assert!(body.contains("AppSnapshot") && body.contains("PreparedPatch") && body.contains("ApprovalMode"));
            b_grep_bytes += body.len();
        }
        let b_grep_ms = t_b_grep.elapsed().as_secs_f64() * 1000.0;

        // Compound command classification A (without rules) vs B (with prefix_rule)
        let compound_cmds = [
            "cd src-tauri && pnpm test --filter ui",
            "Set-Location packages/app; cargo check --release",
            "cd frontend && npm run dev",
        ];
        let rules = vec!["pnpm test".to_string(), "npm run".to_string()];
        let t_cls_a = Instant::now();
        let mut a_medium_count = 0usize;
        for _ in 0..1000 {
            for c in &compound_cmds {
                if classify_command_with_rules(c, &[]) != RiskLevel::Low {
                    a_medium_count += 1;
                }
            }
        }
        let a_cls_ms = t_cls_a.elapsed().as_secs_f64() * 1000.0;

        let t_cls_b = Instant::now();
        let mut b_low_count = 0usize;
        for _ in 0..1000 {
            for c in &compound_cmds {
                if classify_command_with_rules(c, &rules) == RiskLevel::Low {
                    b_low_count += 1;
                }
            }
        }
        let b_cls_ms = t_cls_b.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(a_medium_count, 2000);
        assert_eq!(b_low_count, 3000);

        // AGENTS.md auto-discovery + revert_turn_changes timing on synthetic temp workspace
        let ws_rev = tmp.0.join("RevertBench");
        std::fs::create_dir_all(&ws_rev).unwrap();
        std::fs::write(ws_rev.join("AGENTS.md"), "# Rules\nAlways test.\n").unwrap();
        std::fs::write(ws_rev.join("mod.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
        let canon_rev = clean_canonical_path(&ws_rev).unwrap();
        db.add_workspace(&canon_rev.to_string_lossy(), "RevertBench").unwrap();
        let rev_id = db.list_workspaces().unwrap().into_iter().find(|w| w.name == "RevertBench").unwrap().id;
        db.set_active_workspace(rev_id).unwrap();

        let t_agents = Instant::now();
        let (_, _, sc_rev) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_chat", serde_json::json!({"title":"Revert Bench","message":"Testar revert"}), 9001),
        ).await;
        let agents_start_ms = t_agents.elapsed().as_secs_f64() * 1000.0;
        assert!(sc_rev.contains("Always test."));
        let rev_turn_id = db.list_chat_turns(5).unwrap()[0].id;

        let _ = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Update File: mod.rs\n@@\n-pub fn v() -> i32 { 1 }\n+pub fn v() -> i32 { 2 }\n*** End Patch"}), 9002),
        ).await;
        let t_rev = Instant::now();
        let restored_count = core.revert_turn_changes(rev_turn_id).unwrap();
        let revert_ms = t_rev.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(restored_count, 1);
        assert_eq!(std::fs::read_to_string(ws_rev.join("mod.rs")).unwrap(), "pub fn v() -> i32 { 1 }\n");

        let total_a_ms = a_read_ms + a_grep_ms;
        let total_b_ms = b_read_ms + b_grep_ms;
        println!("\n=== A/B BENCHMARK: CODEX UPGRADES OVER HTTP MCP ({rounds} rounds) ===");
        println!(
            "[1] read_file (4 files):  A (4 HTTP calls/round) = {:.2} ms ({a_read_bytes} B) | B (1 batched paths call/round) = {:.2} ms ({b_read_bytes} B) -> {:.2}x mais rapido, 75% menos round-trips",
            a_read_ms, b_read_ms, a_read_ms / b_read_ms.max(0.001)
        );
        println!(
            "[2] grep_files (3 terms): A (3 HTTP calls/round) = {:.2} ms ({a_grep_bytes} B) | B (1 regex '|' call/round)    = {:.2} ms ({b_grep_bytes} B) -> {:.2}x mais rapido, 67% menos round-trips",
            a_grep_ms, b_grep_ms, a_grep_ms / b_grep_ms.max(0.001)
        );
        println!(
            "[3] Combined MCP explore: A (70 HTTP calls) = {:.2} ms | B (20 HTTP calls) = {:.2} ms -> {:.2}x mais rapido (-71.4% round-trips)",
            total_a_ms, total_b_ms, total_a_ms / total_b_ms.max(0.001)
        );
        println!(
            "[4] Compound prefix_rule x3000: A (no rules: 2000/3000 Medium/approval) = {:.3} ms | B (with rules: 3000/3000 Low/auto) = {:.3} ms",
            a_cls_ms, b_cls_ms
        );
        println!(
            "[5] Turn-1 AGENTS.md discovery (start_chat): {:.2} ms | revert_turn_changes ({restored_count} file): {:.3} ms",
            agents_start_ms, revert_ms
        );

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn host_origin_and_isolated_preview_token_guards_enforce_auth() {
        let host_hdr = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, header::HeaderValue::from_str(v).unwrap());
            h
        };
        assert!(!is_allowed_host(&host_hdr("[::1]evil.com"), None));
        assert!(!is_allowed_host(&host_hdr(".trycloudflare.com"), None));
        assert!(!is_allowed_host(
            &host_hdr("a.trycloudflare.com"),
            Some("b.trycloudflare.com")
        ));
        assert!(is_allowed_host(&host_hdr("localhost:47921"), None));

        let mut hdrs = HeaderMap::new();
        hdrs.insert(
            header::ORIGIN,
            header::HeaderValue::from_static("https://evil.com"),
        );
        assert!(!is_allowed_origin(&hdrs, None));
        hdrs.insert(
            header::ORIGIN,
            header::HeaderValue::from_static("https://chatgpt.com"),
        );
        assert!(is_allowed_origin(&hdrs, None));

        let tmp = TempGuard::new();
        let db = Arc::new(Database::open(&tmp.0.join("state.db")).unwrap());
        db.set_setting("armed", "true").unwrap();
        let master_token = db.capability_token().unwrap();
        let previews = Arc::new(PreviewStore::new());
        let (preview_token, preview_id) = previews.insert_png(vec![0x89, b'P', b'N', b'G']).await.unwrap();
        let (preview_token_2, preview_id_2) = previews.insert_png(vec![0x89, b'P', b'N', b'G']).await.unwrap();
        assert_ne!(master_token, preview_token);
        assert_ne!(preview_token, preview_token_2);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &master_token, Arc::clone(&emit))),
            previews: Arc::clone(&previews),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(core, cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        async fn http_get_status(addr: SocketAddr, path: &str) -> u16 {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.unwrap();
            String::from_utf8_lossy(&raw)
                .lines()
                .next()
                .and_then(|s| s.split_whitespace().nth(1))
                .and_then(|c| c.parse::<u16>().ok())
                .unwrap_or(0)
        }

        // Master capability token must not authorize /preview/
        assert_eq!(
            http_get_status(addr, &format!("/preview/{master_token}/{preview_id}")).await,
            404
        );
        // Per-shot preview token must NOT authorize a different shot ID
        assert_eq!(
            http_get_status(addr, &format!("/preview/{preview_token}/{preview_id_2}")).await,
            404
        );
        // Dedicated preview token serves preview when armed
        assert_eq!(
            http_get_status(addr, &format!("/preview/{preview_token}/{preview_id}")).await,
            200
        );
        // Disarmed state blocks /preview/ with 503
        db.set_setting("armed", "false").unwrap();
        assert_eq!(
            http_get_status(addr, &format!("/preview/{preview_token}/{preview_id}")).await,
            503
        );

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn mcp_unified_harness_engines_e2e() {
        let tmp = TempGuard::new();
        let ws = tmp.0.join("UnifiedRepo");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(ws.join("a.txt"), "a1\na2\na3\na4\n").unwrap();
        std::fs::write(ws.join("b.txt"), "b1\nb2\nb3\nb4\n").unwrap();
        std::fs::write(
            ws.join("package.json"),
            r#"{"name":"unified-repo","scripts":{"build":"echo build_ok","test":"echo test_ok","lint":"echo lint_ok"}}"#,
        )
        .unwrap();

        // Initialize git repo for git_inspect E2E
        let _ = std::process::Command::new("git").args(["init"]).current_dir(&ws).output();
        let _ = std::process::Command::new("git").args(["config", "user.email", "test@gptc.local"]).current_dir(&ws).output();
        let _ = std::process::Command::new("git").args(["config", "user.name", "GPTc Test"]).current_dir(&ws).output();
        let _ = std::process::Command::new("git").args(["add", "."]).current_dir(&ws).output();
        let _ = std::process::Command::new("git").args(["commit", "-m", "initial commit"]).current_dir(&ws).output();

        let db = Arc::new(Database::open(&tmp.0.join("unified.db")).unwrap());
        let canon = clean_canonical_path(&ws).unwrap();
        db.add_workspace(&canon.to_string_lossy(), "UnifiedRepo").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "turbo").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "unified-e2e", "version": "1.0" } }
        }).to_string();
        let (st, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        assert_eq!(st, 200);
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        // 1. tools/list must expose the 17 lean tools (7 redundant removed)
        let (_, _, list_resp) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        )
        .await;
        for t in ["process_manage", "computer_use", "roblox_list_tools", "roblox_call_tool", "browser_inspect", "finish_turn"] {
            assert!(list_resp.contains(t), "missing tool {t} in tools/list");
        }
        for removed in [
            "system_diagnostics",
            "snapshot_manage",
            "project_context",
            "project_ops",
            "git_inspect",
            "kill_session",
            "finish_chat",
        ] {
            assert!(!list_resp.contains(removed), "removed tool {removed} still exposed in tools/list");
        }

        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            })
            .to_string()
        };

        let _ = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_chat", serde_json::json!({"title":"Unified E2E","message":"Testar engines ativas"}), 3),
        )
        .await;

        // 2. Per-file sliced batch read_file ("a.txt:1-2", "b.txt:3-4") + encoding metadata
        let (_, _, read_resp) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("read_file", serde_json::json!({"paths":["a.txt:1-2","b.txt:3-4"]}), 4),
        )
        .await;
        assert!(read_resp.contains("[UTF-8, LF]"), "missing encoding metadata: {read_resp}");
        assert!(read_resp.contains("1: a1") && read_resp.contains("2: a2") && !read_resp.contains("3: a3"), "a.txt slice failed: {read_resp}");
        assert!(read_resp.contains("3: b3") && read_resp.contains("4: b4") && !read_resp.contains("1: b1"), "b.txt slice failed: {read_resp}");

        // 3. Transaction Engine + Automatic internal Snapshot creation + Conflict Detection + Rollback
        let (_, _, patch_resp) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call(
                "apply_patch",
                serde_json::json!({"input":"*** Begin Patch\n*** Update File: a.txt\n@@\n-a1\n+a1_patched\n*** Add File: created_tx.txt\n+hello_tx\n*** End Patch"}),
                5,
            ),
        )
        .await;
        assert!(patch_resp.contains("Snapshot ID: snap-"), "missing auto snapshot ID: {patch_resp}");
        let snap_id = patch_resp
            .split("Snapshot ID: ")
            .nth(1)
            .unwrap()
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .next()
            .unwrap()
            .to_string();

        // Simulate subsequent user manual edit on a.txt -> internal restore without force must detect Conflicts
        let workspaces_list = core.list_workspaces().unwrap();
        std::fs::write(ws.join("a.txt"), "user_modified_later\n").unwrap();
        let conflict_res = crate::snapshots::restore_snapshot(&db, &workspaces_list, &snap_id, None, false);
        assert!(matches!(conflict_res, Err(crate::snapshots::RestoreError::Conflicts(_))), "expected conflict protection");
        assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "user_modified_later\n");

        // Internal force restore restores cleanly
        let restore_out = crate::snapshots::restore_snapshot(&db, &workspaces_list, &snap_id, None, true).unwrap();
        assert!(!restore_out.restored_files.is_empty());
        assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "a1\na2\na3\na4\n");
        assert!(!ws.join("created_tx.txt").exists());

        // 4. Process Manager (process_manage)
        let (_, _, proc_list) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("process_manage", serde_json::json!({"action":"list"}), 10),
        )
        .await;
        assert!(!proc_list.contains("\"isError\":true"), "process_manage list failed: {proc_list}");

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn unified_harness_3way_http_benchmark() {
        fn percentile(sorted: &[f64], p: f64) -> f64 {
            if sorted.is_empty() {
                return 0.0;
            }
            let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
            sorted[idx.min(sorted.len() - 1)]
        }

        let tmp = TempGuard::new();
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let real_root = manifest_dir.parent().unwrap().to_path_buf();

        let db = Arc::new(Database::open(&tmp.0.join("unified_bench.db")).unwrap());
        let canon = clean_canonical_path(&real_root).unwrap();
        db.add_workspace(&canon.to_string_lossy(), "GPT Code").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "turbo").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(PtyManager::new(Some(Arc::clone(&emit)))),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "unified-bench", "version": "1.0" } }
        }).to_string();
        let (st, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        assert_eq!(st, 200);
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            })
            .to_string()
        };

        let (_, _, list_body) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        )
        .await;
        // Extract JSON-RPC payload from SSE frame
        let tools_json_len = list_body
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .find(|l| l.contains("\"tools\""))
            .map(|l| l.len())
            .unwrap_or(list_body.len());

        let _ = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_chat", serde_json::json!({"title":"Unified Bench","message":"Benchmark"}), 3),
        )
        .await;

        let mut req_id = 10;

        // 1. read_file single (7 rounds)
        let mut read_samples = Vec::new();
        for _ in 0..7 {
            req_id += 1;
            let t0 = Instant::now();
            let (c, _, _) = http_post(
                addr,
                &valid_path,
                host,
                Some(&sid),
                &call("read_file", serde_json::json!({"path":"src-tauri/src/models.rs","start_line":1,"end_line":120,"force":true}), req_id),
            )
            .await;
            assert_eq!(c, 200);
            read_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        read_samples.sort_by(|a, b| a.partial_cmp(b).unwrap());

        // 2. batch read_file 4 files with per-file slices (7 rounds)
        let mut batch_samples = Vec::new();
        for _ in 0..7 {
            req_id += 1;
            let t0 = Instant::now();
            let (c, _, _) = http_post(
                addr,
                &valid_path,
                host,
                Some(&sid),
                &call(
                    "read_file",
                    serde_json::json!({
                        "paths":[
                            "src-tauri/src/models.rs:1-120",
                            "src-tauri/src/state.rs:1-120",
                            "src-tauri/src/patch.rs:1-120",
                            "src-tauri/src/security.rs:1-120"
                        ],
                        "force": true
                    }),
                    req_id,
                ),
            )
            .await;
            assert_eq!(c, 200);
            batch_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        batch_samples.sort_by(|a, b| a.partial_cmp(b).unwrap());

        // 3. grep_files 3-term regex (7 rounds)
        let mut grep_samples = Vec::new();
        for _ in 0..7 {
            req_id += 1;
            let t0 = Instant::now();
            let (c, _, _) = http_post(
                addr,
                &valid_path,
                host,
                Some(&sid),
                &call("grep_files", serde_json::json!({"pattern":"AppSnapshot|PreparedPatch|ApprovalMode","glob":"*.rs","limit":200}), req_id),
            )
            .await;
            assert_eq!(c, 200);
            grep_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        grep_samples.sort_by(|a, b| a.partial_cmp(b).unwrap());

        // 4. exec_command (5 rounds)
        let mut exec_samples = Vec::new();
        for _ in 0..5 {
            req_id += 1;
            let t0 = Instant::now();
            let (c, _, _) = http_post(
                addr,
                &valid_path,
                host,
                Some(&sid),
                &call("exec_command", serde_json::json!({"cmd":"echo bench_ok","shell":"cmd","description":"bench"}), req_id),
            )
            .await;
            assert_eq!(c, 200);
            exec_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        exec_samples.sort_by(|a, b| a.partial_cmp(b).unwrap());

        // 5. apply_patch (add + update + delete) + automatic internal snapshot + internal rollback (7 rounds)
        let patch_ws = tmp.0.join("PatchBenchWs");
        std::fs::create_dir_all(&patch_ws).unwrap();
        std::fs::write(patch_ws.join("target.txt"), "line1\nline2\nline3\n").unwrap();
        std::fs::write(patch_ws.join("to_del.txt"), "bye\n").unwrap();
        let canon_pws = clean_canonical_path(&patch_ws).unwrap();
        db.add_workspace(&canon_pws.to_string_lossy(), "PatchBenchWs").unwrap();
        let pws_id = db.list_workspaces().unwrap().into_iter().find(|w| w.name == "PatchBenchWs").unwrap().id;
        db.set_active_workspace(pws_id).unwrap();
        let patch_workspaces = db.list_workspaces().unwrap();

        let mut patch_samples = Vec::new();
        let mut rollback_samples = Vec::new();
        for _ in 0..7 {
            req_id += 1;
            let t0 = Instant::now();
            let (_, _, p_body) = http_post(
                addr,
                &valid_path,
                host,
                Some(&sid),
                &call(
                    "apply_patch",
                    serde_json::json!({
                        "input": "*** Begin Patch\n*** Update File: target.txt\n@@\n-line2\n+line2_mod\n*** Add File: added.txt\n+new_file\n*** Delete File: to_del.txt\n*** End Patch"
                    }),
                    req_id,
                ),
            )
            .await;
            patch_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            let snap_id = p_body
                .split("Snapshot ID: ")
                .nth(1)
                .unwrap()
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .next()
                .unwrap()
                .to_string();

            let t_rb = Instant::now();
            crate::snapshots::restore_snapshot(&db, &patch_workspaces, &snap_id, None, true).unwrap();
            rollback_samples.push(t_rb.elapsed().as_secs_f64() * 1000.0);
        }
        patch_samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
        rollback_samples.sort_by(|a, b| a.partial_cmp(b).unwrap());

        // 7. browser_inspect cold start + warm pool 3x
        let html_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let html_addr = html_listener.local_addr().unwrap();
        let html_router = axum::Router::new().route(
            "/",
            axum::routing::get(|| async {
                axum::response::Html(
                    r#"<!doctype html><html><body><h1 id="title">Unified Bench</h1><button id="btn" onclick="document.getElementById('title').textContent='Clicked'">Run</button></body></html>"#,
                )
            }),
        );
        let html_task = tokio::spawn(async move {
            let _ = axum::serve(html_listener, html_router).await;
        });
        let page_url = format!("http://127.0.0.1:{}/", html_addr.port());

        // Shut down pool first so we measure true cold start vs warm pool 3x
        crate::browser_tool::global_browser_pool().shutdown().await;

        req_id += 1;
        let t_cold = Instant::now();
        let (_, _, b_cold) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call(
                "browser_inspect",
                serde_json::json!({
                    "url": page_url,
                    "include_image": false,
                    "actions": [{"type":"wait_for","selector":"#btn","timeout_ms":3000},{"type":"click","selector":"text:Run"}]
                }),
                req_id,
            ),
        )
        .await;
        assert!(b_cold.contains("Clicked"), "{b_cold}");
        let browser_cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;

        let mut browser_warm_samples = Vec::new();
        for _ in 0..3 {
            req_id += 1;
            let t_w = Instant::now();
            let (_, _, b_warm) = http_post(
                addr,
                &valid_path,
                host,
                Some(&sid),
                &call(
                    "browser_inspect",
                    serde_json::json!({
                        "url": page_url,
                        "include_image": false,
                        "actions": [{"type":"wait_for","selector":"#btn","timeout_ms":3000},{"type":"click","selector":"text:Run"}]
                    }),
                    req_id,
                ),
            )
            .await;
            assert!(b_warm.contains("Clicked"), "{b_warm}");
            browser_warm_samples.push(t_w.elapsed().as_secs_f64() * 1000.0);
        }
        browser_warm_samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
        html_task.abort();

        println!("\n================ GPTc UPDATED HARNESS HTTP BENCHMARK ================");
        println!("tools_count: 17 | tools_schema_bytes: {tools_json_len} (~{} est. tokens)", tools_json_len / 4);
        println!("read_file (120 lines):          median = {:.2} ms | p95 = {:.2} ms", percentile(&read_samples, 0.5), percentile(&read_samples, 0.95));
        println!("batch_read (4 files sliced):    median = {:.2} ms | p95 = {:.2} ms", percentile(&batch_samples, 0.5), percentile(&batch_samples, 0.95));
        println!("grep_files (3-term regex):      median = {:.2} ms | p95 = {:.2} ms", percentile(&grep_samples, 0.5), percentile(&grep_samples, 0.95));
        println!("apply_patch (add+upd+del+snap): median = {:.2} ms | p95 = {:.2} ms", percentile(&patch_samples, 0.5), percentile(&patch_samples, 0.95));
        println!("internal_snapshot (rollback):   median = {:.2} ms | p95 = {:.2} ms", percentile(&rollback_samples, 0.5), percentile(&rollback_samples, 0.95));
        println!("exec_command (cmd echo):        median = {:.2} ms | p95 = {:.2} ms", percentile(&exec_samples, 0.5), percentile(&exec_samples, 0.95));
        println!("browser_inspect (cold start):   {:.2} ms", browser_cold_ms);
        println!("browser_inspect (warm pool 3x): median = {:.2} ms | p95 = {:.2} ms", percentile(&browser_warm_samples, 0.5), percentile(&browser_warm_samples, 0.95));
        println!("=====================================================================\n");

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn deferred_patch_toctou_and_turn_revert_conflict_safety() {
        let tmp = TempGuard::new();
        let ws = tmp.0.join("repo_tx");
        std::fs::create_dir_all(&ws).unwrap();
        let target_del = ws.join("del.txt");
        let target_mod = ws.join("mod.txt");
        std::fs::write(&target_del, "initial_del\n").unwrap();
        std::fs::write(&target_mod, "before_mod\n").unwrap();

        let db = Arc::new(Database::open(&tmp.0.join("tx_safety.db")).unwrap());
        let canon = clean_canonical_path(&ws).unwrap();
        db.add_workspace(&canon.to_string_lossy(), "repo_tx").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "default").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(crate::pty_manager::PtyManager::new(None)),
            tunnel: Arc::new(crate::tunnel::TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(crate::browser_tool::PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "toctou-e2e", "version": "1.0" } }
        }).to_string();
        let (_, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }).to_string()
        };

        let _ = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_chat", serde_json::json!({"title":"TOCTOU E2E","message":"Test TOCTOU"}), 1),
        ).await;

        // 1. Delete patch auto-applies in Default mode without approval dialog!
        let (_, _, del_auto_res) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Delete File: del.txt\n*** End Patch"}), 2),
        ).await;
        assert!(del_auto_res.contains("Patch aplicado"), "expected auto-apply in default mode: {del_auto_res}");
        assert!(!target_del.exists());

        // 2. Sensitive file patch requires approval in RequestReview mode; modify externally while pending -> TOCTOU aborts!
        let target_env = ws.join(".env");
        std::fs::write(&target_env, "API_KEY=initial\n").unwrap();
        db.set_setting("approval_mode", "request_review").unwrap();

        let approve_core = Arc::clone(&core);
        let env_clone = target_env.clone();
        let approver = tokio::spawn(async move {
            for _ in 0..80 {
                if let Ok(pending) = approve_core.db.list_pending_approvals() {
                    if let Some(item) = pending.into_iter().find(|p| p.tool_name == "apply_patch") {
                        // User externally edits .env BEFORE clicking approve!
                        std::fs::write(&env_clone, "API_KEY=user_saved_secret\n").unwrap();
                        let _ = approve_core.db.resolve_approval(item.id, true);
                        approve_core.approvals.notify_resolution(item.id, true).await;
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        });
        let (_, _, env_res) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Update File: .env\n@@\n-API_KEY=initial\n+API_KEY=ai_override\n*** End Patch"}), 3),
        ).await;
        let _ = approver.await;
        assert!(env_res.contains("TOCTOU"), "expected TOCTOU abort: {env_res}");
        assert_eq!(std::fs::read_to_string(&target_env).unwrap(), "API_KEY=user_saved_secret\n");

        // 3. Apply non-destructive update in default mode, then user edits mod.txt; revert_turn_changes must refuse!
        db.set_setting("approval_mode", "default").unwrap();
        let (_, _, upd_res) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("apply_patch", serde_json::json!({"input":"*** Begin Patch\n*** Update File: mod.txt\n@@\n-before_mod\n+ai_mod\n*** End Patch"}), 4),
        ).await;
        assert!(upd_res.contains("Patch aplicado"), "{upd_res}");

        let _ = http_post(addr, &valid_path, host, Some(&sid), &call("finish_turn", serde_json::json!({"summary":"Done"}), 4)).await;
        let snap = core.snapshot().await.unwrap();
        let turn_id = *snap.reversible_turn_ids.first().expect("expected reversible turn_id");

        // User modifies mod.txt after the turn finished!
        std::fs::write(&target_mod, "user_post_turn_edit\n").unwrap();
        let revert_err = core.revert_turn_changes(turn_id).unwrap_err();
        assert!(revert_err.to_string().contains("Conflito") || revert_err.to_string().contains("modificado"), "{revert_err}");
        assert_eq!(std::fs::read_to_string(&target_mod).unwrap(), "user_post_turn_edit\n");

        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn subproject_dev_servers_have_distinct_identities_and_do_not_clobber_siblings() {
        let tmp = TempGuard::new();
        let ws = tmp.0.join("monorepo_ws");
        let web_dir = ws.join("apps").join("web");
        let api_dir = ws.join("apps").join("api");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::create_dir_all(&api_dir).unwrap();

        std::fs::write(
            web_dir.join("package.json"),
            r#"{"name":"web","scripts":{"dev":"node -e \"console.log('WEB_READY');setInterval(()=>{},1000)\""}}"#,
        ).unwrap();
        std::fs::write(
            api_dir.join("package.json"),
            r#"{"name":"api","scripts":{"dev":"node -e \"console.log('API_READY');setInterval(()=>{},1000)\""}}"#,
        ).unwrap();

        let db = Arc::new(Database::open(&tmp.0.join("dev_mono.db")).unwrap());
        let canon = clean_canonical_path(&ws).unwrap();
        db.add_workspace(&canon.to_string_lossy(), "monorepo").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "turbo").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(crate::pty_manager::PtyManager::new(None)),
            tunnel: Arc::new(TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "dev-id", "version": "1.0" } }
        }).to_string();
        let (_, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }).to_string()
        };

        // Start two sibling background processes via exec_command in apps/web and apps/api
        let (_, _, web_res) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("exec_command", serde_json::json!({
                "cmd": "node -e \"console.log('WEB_READY');setInterval(()=>{},1000)\"",
                "workdir": web_dir.to_string_lossy(),
                "shell": "cmd",
                "yield_time_ms": 800
            }), 1),
        ).await;
        let (_, _, api_res) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("exec_command", serde_json::json!({
                "cmd": "node -e \"console.log('API_READY');setInterval(()=>{},1000)\"",
                "workdir": api_dir.to_string_lossy(),
                "shell": "cmd",
                "yield_time_ms": 800
            }), 2),
        ).await;
        assert!(web_res.contains("session_id:"), "{web_res}");
        assert!(api_res.contains("session_id:"), "{api_res}");

        let (_, _, list_res) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("process_manage", serde_json::json!({"action":"list"}), 3),
        ).await;
        let list_payload = list_res
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .find_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .unwrap();
        let list_txt = list_payload["result"]["content"][0]["text"].as_str().unwrap();
        let procs: Vec<serde_json::Value> = serde_json::from_str(list_txt).unwrap();
        assert_eq!(procs.iter().filter(|p| p["alive"] == true).count(), 2);

        let web_sid = procs
            .iter()
            .find(|p| p["workdir"].as_str().unwrap_or("").replace('\\', "/").ends_with("apps/web"))
            .unwrap()["session_id"]
            .as_u64()
            .unwrap();

        // Kill ONLY apps/web via process_manage, leaving apps/api alive!
        let (_, _, kill_res) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("process_manage", serde_json::json!({"action":"kill","session_id":web_sid}), 4),
        ).await;
        assert!(kill_res.contains("encerrada"), "{kill_res}");

        let after_stop = core.pty.list_processes().await;
        let remaining_live: Vec<_> = after_stop.iter().filter(|p| p.alive).collect();
        assert_eq!(remaining_live.len(), 1, "{remaining_live:?}");
        assert!(remaining_live[0].workdir.replace('\\', "/").ends_with("apps/api"));

        core.pty.shutdown_all().await;
        cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn mcp_item10_schema_enums_agents_dedup_pagination_and_verbosity() {
        let dir = TempGuard::new();
        let ws = dir.0.join("ws_item10");
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::write(ws.join("AGENTS.md"), "Regra inicial AGENTS.md v1").unwrap();
        std::fs::write(ws.join("alpha.txt"), "needle one\nneedle two\n").unwrap();
        std::fs::write(ws.join("beta.txt"), "needle three\n").unwrap();
        std::fs::write(ws.join("gamma.txt"), "other line\n").unwrap();

        let _ = std::process::Command::new("git").args(["init"]).current_dir(&ws).output();
        let _ = std::process::Command::new("git").args(["config", "user.email", "t@t.com"]).current_dir(&ws).output();
        let _ = std::process::Command::new("git").args(["config", "user.name", "Test"]).current_dir(&ws).output();
        let _ = std::process::Command::new("git").args(["add", "."]).current_dir(&ws).output();
        let _ = std::process::Command::new("git").args(["commit", "-m", "init"]).current_dir(&ws).output();
        std::fs::write(ws.join("alpha.txt"), "needle one\nneedle two\nchanged line\n").unwrap();

        let db_path = dir.0.join("item10.db");
        let db = Arc::new(Database::open(&db_path).unwrap());
        let canon = clean_canonical_path(&ws).unwrap();
        db.add_workspace(&canon.to_string_lossy(), "ws_item10").unwrap();
        db.set_setting("armed", "true").unwrap();
        db.set_setting("approval_mode", "turbo").unwrap();
        let token = db.capability_token().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let emit: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let core = Arc::new(AppCore {
            db: Arc::clone(&db),
            approvals: Arc::new(ApprovalHub::new()),
            pty: Arc::new(crate::pty_manager::PtyManager::new(None)),
            tunnel: Arc::new(crate::tunnel::TunnelManager::new(addr.port(), &token, Arc::clone(&emit))),
            previews: Arc::new(crate::browser_tool::PreviewStore::new()),
            desktop: Arc::new(crate::desktop_tool::DesktopControlTracker::new_isolated()),
            cache: Arc::new(crate::tool_cache::ToolCache::new()),
            diagnostics: Arc::new(crate::diagnostics::DiagnosticsTracker::new()),
            roblox: Arc::new(crate::roblox_mcp::RobloxMcpBridge::new()),
            tx_lock: Arc::new(std::sync::Mutex::new(())),
            mcp_port: addr.port(),
            emit_change: emit,
        });

        let cancel = CancellationToken::new();
        let router = build_http_router(Arc::clone(&core), cancel.clone());
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(server_cancel.cancelled_owned())
                .await;
        });

        let valid_path = format!("/mcp/{token}");
        let host = "localhost";
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "item10-test", "version": "1.0" } }
        }).to_string();
        let (_, sid_opt, _) = http_post(addr, &valid_path, host, None, &init).await;
        let sid = sid_opt.unwrap();
        let _ = http_post(addr, &valid_path, host, Some(&sid), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;

        let parse_sse = |raw: &str| -> serde_json::Value {
            for line in raw.lines() {
                if let Some(json_str) = line.strip_prefix("data: ") {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(json_str) {
                        return v;
                    }
                }
            }
            serde_json::from_str(raw).unwrap()
        };
        let call = |name: &str, arguments: serde_json::Value, id: i32| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }).to_string()
        };

        // 1. tools/list schema enums + readOnlyHint on roblox_list_tools (17 lean tools)
        let (_, _, list_raw) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/list","params":{}}"#,
        ).await;
        let list_json = parse_sse(&list_raw);
        let tools = list_json["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 17, "must expose the exact 17 lean MCP tools");

        let find_tool = |name: &str| -> &serde_json::Value {
            tools.iter().find(|t| t["name"].as_str() == Some(name)).unwrap()
        };
        for kept in ["computer_use", "roblox_list_tools", "roblox_call_tool", "browser_inspect", "process_manage", "finish_turn"] {
            let _ = find_tool(kept);
        }
        for removed in ["system_diagnostics", "snapshot_manage", "project_context", "project_ops", "git_inspect", "kill_session", "finish_chat"] {
            assert!(tools.iter().all(|t| t["name"].as_str() != Some(removed)), "removed tool {removed} still present");
        }
        assert!(find_tool("process_manage")["inputSchema"]["properties"]["action"]["enum"].is_array());
        assert!(find_tool("computer_use")["inputSchema"]["properties"]["action"]["enum"].is_array());
        assert!(find_tool("exec_command")["inputSchema"]["properties"]["shell"]["enum"].is_array());
        assert_eq!(
            find_tool("roblox_list_tools")["annotations"]["readOnlyHint"],
            serde_json::json!(true)
        );

        // 2. AGENTS.md hash deduplication across start_chat -> start_turn -> edit -> start_turn
        let (_, _, sc_raw) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_chat", serde_json::json!({"title":"Item 10","message":"Test AGENTS dedup"}), 11),
        ).await;
        let sc_text = parse_sse(&sc_raw)["result"]["content"][0]["text"].as_str().unwrap().to_string();
        let sc_val: serde_json::Value = serde_json::from_str(&sc_text).unwrap();
        assert_eq!(sc_val["agents_md_status"], "injected");
        assert!(sc_val["agents_md"].as_str().unwrap().contains("Regra inicial AGENTS.md v1"));
        let chat_id = sc_val["chat_id"].as_i64().unwrap();

        let (_, _, st1_raw) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_turn", serde_json::json!({"chat_id":chat_id,"message":"Segundo turno mesmo AGENTS"}), 12),
        ).await;
        let st1_val: serde_json::Value = serde_json::from_str(
            parse_sse(&st1_raw)["result"]["content"][0]["text"].as_str().unwrap(),
        ).unwrap();
        assert_eq!(st1_val["agents_md_status"], "unchanged");
        assert!(st1_val["agents_md"].is_null());

        std::fs::write(ws.join("AGENTS.md"), "Regra atualizada AGENTS.md v2").unwrap();
        let (_, _, st2_raw) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("start_turn", serde_json::json!({"chat_id":chat_id,"message":"Terceiro turno AGENTS atualizado"}), 13),
        ).await;
        let st2_val: serde_json::Value = serde_json::from_str(
            parse_sse(&st2_raw)["result"]["content"][0]["text"].as_str().unwrap(),
        ).unwrap();
        assert_eq!(st2_val["agents_md_status"], "updated");
        assert!(st2_val["agents_md"].as_str().unwrap().contains("Regra atualizada AGENTS.md v2"));

        // 3. Pagination & files_only
        let (_, _, grep_raw) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("grep_files", serde_json::json!({"pattern":"needle","files_only":true}), 15),
        ).await;
        let grep_text = parse_sse(&grep_raw)["result"]["content"][0]["text"].as_str().unwrap().to_string();
        assert!(grep_text.contains("files_only=true"), "{grep_text}");
        assert!(grep_text.contains("ocorrencia(s)"), "{grep_text}");

        let (_, _, listdir_raw) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("list_dir", serde_json::json!({"offset":1,"limit":2}), 16),
        ).await;
        let listdir_text = parse_sse(&listdir_raw)["result"]["content"][0]["text"].as_str().unwrap().to_string();
        assert!(listdir_text.contains("offset=1, truncated=true") && listdir_text.contains("(2 itens,"), "{listdir_text}");

        let (_, _, find_raw) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("find_files", serde_json::json!({"pattern":"*.txt","offset":1,"limit":1}), 17),
        ).await;
        let find_text = parse_sse(&find_raw)["result"]["content"][0]["text"].as_str().unwrap().to_string();
        assert!(find_text.contains("beta.txt") && find_text.contains("mostrando 2-2 de 3; use offset=2"), "{find_text}");

        // 4. Structured error JSON + early error telemetry
        let (_, _, err_raw) = http_post(
            addr,
            &valid_path,
            host,
            Some(&sid),
            &call("process_manage", serde_json::json!({"action":"nonexistent_action"}), 19),
        ).await;
        let err_res = &parse_sse(&err_raw)["result"];
        assert_eq!(err_res["isError"], serde_json::json!(true));
        let err_payload: serde_json::Value = serde_json::from_str(
            err_res["content"][0]["text"].as_str().unwrap(),
        ).unwrap();
        assert_eq!(err_payload["error"]["code"], "INVALID_ACTION");
        assert!(core.diagnostics.snapshot().total_tool_errors >= 1);

        cancel.cancel();
        let _ = server_task.await;
    }
}
