//! Motor de áudio: dois processos filhos (`pipewire -c <conf>`), um para a saída e um para o
//! microfone, gerenciados por `AudioEngine`.
//!
//! Por que processo filho e não `pw-cli load-module`: um módulo carregado por `pw-cli` vive no
//! contexto daquele processo `pw-cli` e some quando ele termina, então não há como removê-lo
//! depois de forma confiável. Um filho com arquivo próprio é encerrado por PID, e os nós que ele
//! criou desaparecem com ele. Nada é reiniciado no daemon do usuário.
//!
//! Como o filho roda sem `protocol-native`, ele não cria socket e conecta-se como cliente ao
//! `pipewire-0` do usuário.
//!
//! Padrão de áudio: ao ativar um pipeline, o padrão anterior (configurado) é gravado em
//! `state.toml` e o novo padrão é o nó virtual. Ao desativar, o padrão anterior é restaurado
//! pelo nome, mesmo que o dispositivo esteja desconectado. O arquivo sobrevive a um crash.
//!
//! Todas as operações são bloqueantes. Chame a partir de uma thread de trabalho, não da UI.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::AudioError;
use super::conf::{MIC_SOURCE_NAME, OUTPUT_SINK_NAME, render_input_conf, render_output_conf};
use super::discovery::{AudioDevices, discover, e_virtual, node_id_in, pw_dump};
use super::model::{AudioConfig, EqGraph};

/// Estado de um pipeline (saída ou microfone).
#[derive(Default)]
struct Pipeline {
    /// Nome base dos arquivos: `<base>.conf`, `<base>.pid`, `<base>.log`.
    base: &'static str,
    child: Option<Child>,
    conf_text: Option<String>,
    target: Option<String>,
}

/// Estado persistido: padrões anteriores à ativação, para restaurar depois de um crash.
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prev_sink: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prev_source: Option<String>,
}

/// Situação atual, para a UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStatus {
    /// O daemon do PipeWire respondeu.
    pub pipewire_running: bool,
    /// Algum dos dois pipelines do RustVoltage está rodando.
    pub engine_running: bool,
    pub output_running: bool,
    pub input_running: bool,
    /// `node.name` do alto-falante ou fone em uso pelo pipeline de saída.
    pub output_target: Option<String>,
    /// `node.name` do microfone em uso pelo pipeline de entrada.
    pub input_target: Option<String>,
    /// Último erro, em pt-BR, ou `None`.
    pub last_error: Option<String>,
}

/// Gerenciador dos pipelines de áudio do RustVoltage.
pub struct AudioEngine {
    dir: PathBuf,
    saida: Pipeline,
    entrada: Pipeline,
    last_error: Option<String>,
}

/// Diretório padrão: `$XDG_DATA_HOME/rustvoltage/audio`. Sem `None` se não houver `HOME`.
pub fn default_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("org", "rustvoltage", "rustvoltage")
        .map(|d| d.data_local_dir().join("audio"))
}

impl AudioEngine {
    /// Cria o gerenciador em `dir` e encerra processos órfãos de execuções anteriores.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let mut eng = Self {
            dir: dir.into(),
            saida: Pipeline {
                base: "output",
                ..Default::default()
            },
            entrada: Pipeline {
                base: "mic",
                ..Default::default()
            },
            last_error: None,
        };
        eng.encerrar_orfaos();
        // Se o app caiu sem `Drop`, o padrão pode ter ficado no sink virtual. Devolve ao anterior.
        if let Ok(d) = discover() {
            eng.restaurar_padroes(&d);
        }
        eng
    }

    /// Diretório dos arquivos gerados.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Conteúdo do arquivo de configuração da saída em execução, ou o último gerado.
    pub fn output_conf(&self) -> Option<&str> {
        self.saida.conf_text.as_deref()
    }

    /// Conteúdo do arquivo de configuração do microfone em execução, ou o último gerado.
    pub fn input_conf(&self) -> Option<&str> {
        self.entrada.conf_text.as_deref()
    }

    /// Aplica a configuração. Idempotente: se os pipelines já correspondem a `cfg`, nada muda.
    ///
    /// Retorna `Err` só para configuração inválida. Falhas de execução (PipeWire fora do ar,
    /// ferramenta ausente, dispositivo sumido) ficam em `AudioStatus::last_error`.
    pub fn apply(&mut self, cfg: &AudioConfig) -> Result<AudioStatus, AudioError> {
        cfg.validate()?;
        self.verificar_filhos();

        let devices = match discover() {
            Ok(d) => d,
            Err(e) => {
                // Sem PipeWire não há o que aplicar. Derruba o que houver sem tentar restaurar.
                self.derrubar_processos();
                self.last_error = Some(e.to_string());
                return Ok(self.status_sem_pipewire());
            }
        };

        // Os dois lados são aplicados sempre; o primeiro erro é o que aparece na UI.
        let r_saida = self.aplicar_saida(cfg, &devices);
        let r_entrada = self.aplicar_entrada(cfg, &devices);
        self.last_error = r_saida.err().or(r_entrada.err()).map(|e| e.to_string());
        Ok(self.status_com())
    }

    /// Situação atual, sem alterar nada além de detectar processos mortos.
    pub fn status(&mut self) -> AudioStatus {
        self.verificar_filhos();
        match discover() {
            Ok(_) => self.status_com(),
            Err(e) => {
                self.last_error.get_or_insert_with(|| e.to_string());
                self.status_sem_pipewire()
            }
        }
    }

    /// Encerra os dois pipelines e restaura os padrões anteriores. Os arquivos ficam no disco.
    pub fn shutdown(&mut self) {
        if self.saida.child.is_none() && self.entrada.child.is_none() {
            return;
        }
        self.derrubar_processos();
        if let Ok(d) = discover() {
            self.restaurar_padroes(&d);
        }
    }

    /// Desativa tudo: `shutdown`, mais remoção dos arquivos gerados (`*.conf`, `*.pid`, `*.log`,
    /// `state.toml`). O diretório em si é mantido.
    pub fn disable_all(&mut self) -> Result<(), AudioError> {
        self.shutdown();
        self.last_error = None;
        for nome in [
            "output.conf",
            "mic.conf",
            "output.pid",
            "mic.pid",
            "output.log",
            "mic.log",
            "state.toml",
        ] {
            let p = self.dir.join(nome);
            if p.exists() {
                fs::remove_file(&p).map_err(|source| AudioError::Io {
                    path: p.clone(),
                    source,
                })?;
            }
        }
        self.saida.conf_text = None;
        self.entrada.conf_text = None;
        self.saida.target = None;
        self.entrada.target = None;
        Ok(())
    }

    // ---- pipelines -------------------------------------------------------------------------

    fn aplicar_saida(
        &mut self,
        cfg: &AudioConfig,
        devices: &AudioDevices,
    ) -> Result<(), AudioError> {
        let Some(graph) = EqGraph::for_preset(cfg.output.preset, &cfg.output.custom_gains_db)
        else {
            return self.parar_saida(devices);
        };
        let state = self.ler_estado();
        let alvo = resolver_alvo(
            cfg.output.target.as_deref(),
            &devices.sinks,
            devices.default_sink.as_deref(),
            state.prev_sink.as_deref(),
            super::discovery::DeviceKind::Speakers,
        )?;
        let texto = render_output_conf(&graph, &alvo);
        let ja_ok = self.saida.child.is_some()
            && self.saida.conf_text.as_deref() == Some(texto.as_str())
            && self.saida.target.as_deref() == Some(alvo.as_str());
        if ja_ok {
            return Ok(());
        }
        self.parar_pipeline_sem_padrao(Lado::Saida);
        self.iniciar(Lado::Saida, &texto, &alvo, devices)
    }

    fn aplicar_entrada(
        &mut self,
        cfg: &AudioConfig,
        devices: &AudioDevices,
    ) -> Result<(), AudioError> {
        if !cfg.input.ativo() {
            return self.parar_entrada(devices);
        }
        let state = self.ler_estado();
        let alvo = resolver_alvo(
            cfg.input.target.as_deref(),
            &devices.sources,
            devices.default_source.as_deref(),
            state.prev_source.as_deref(),
            super::discovery::DeviceKind::Microphone,
        )?;
        let texto = render_input_conf(&cfg.input, &alvo);
        let ja_ok = self.entrada.child.is_some()
            && self.entrada.conf_text.as_deref() == Some(texto.as_str())
            && self.entrada.target.as_deref() == Some(alvo.as_str());
        if ja_ok {
            return Ok(());
        }
        self.parar_pipeline_sem_padrao(Lado::Entrada);
        self.iniciar(Lado::Entrada, &texto, &alvo, devices)
    }

    fn parar_saida(&mut self, devices: &AudioDevices) -> Result<(), AudioError> {
        self.parar_pipeline_sem_padrao(Lado::Saida);
        self.restaurar_padrao(Lado::Saida, devices);
        Ok(())
    }

    fn parar_entrada(&mut self, devices: &AudioDevices) -> Result<(), AudioError> {
        self.parar_pipeline_sem_padrao(Lado::Entrada);
        self.restaurar_padrao(Lado::Entrada, devices);
        Ok(())
    }

    /// Escreve o arquivo, sobe o processo, espera o nó aparecer e torna-o o padrão.
    fn iniciar(
        &mut self,
        lado: Lado,
        texto: &str,
        alvo: &str,
        devices: &AudioDevices,
    ) -> Result<(), AudioError> {
        let base = self.pipeline(lado).base;
        fs::create_dir_all(&self.dir).map_err(|source| AudioError::Io {
            path: self.dir.clone(),
            source,
        })?;
        let conf = self.dir.join(format!("{base}.conf"));
        fs::write(&conf, texto).map_err(|source| AudioError::Io {
            path: conf.clone(),
            source,
        })?;

        let log_path = self.dir.join(format!("{base}.log"));
        let log = File::create(&log_path).map_err(|source| AudioError::Io {
            path: log_path.clone(),
            source,
        })?;
        let log_err = log.try_clone().map_err(|source| AudioError::Io {
            path: log_path.clone(),
            source,
        })?;
        let filho = Command::new("pipewire")
            .arg("-c")
            .arg(&conf)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => AudioError::ToolMissing("pipewire"),
                _ => AudioError::PipeWireUnavailable(e.to_string()),
            })?;
        let pid = filho.id();
        fs::write(self.dir.join(format!("{base}.pid")), pid.to_string()).ok();
        {
            let p = self.pipeline_mut(lado);
            p.child = Some(filho);
            p.conf_text = Some(texto.to_string());
            p.target = Some(alvo.to_string());
        }

        let nome_no = lado.nome_no();
        let Some(id) = esperar_no(nome_no) else {
            self.parar_pipeline_sem_padrao(lado);
            return Err(AudioError::PipeWireUnavailable(format!(
                "o nó {nome_no} não apareceu em 5 s; veja {}",
                log_path.display()
            )));
        };

        // Guarda o padrão anterior (se não for o nosso), para restaurar depois.
        let mut state = self.ler_estado();
        let anterior = match lado {
            Lado::Saida => devices.default_sink.clone(),
            Lado::Entrada => devices.default_source.clone(),
        };
        if let Some(nome) = anterior {
            match lado {
                Lado::Saida => state.prev_sink = Some(nome),
                Lado::Entrada => state.prev_source = Some(nome),
            }
            self.gravar_estado(&state)?;
        }

        let saida = Command::new("wpctl")
            .args(["set-default", &id.to_string()])
            .output()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => AudioError::ToolMissing("wpctl"),
                _ => AudioError::Command {
                    tool: "wpctl",
                    message: e.to_string(),
                },
            })?;
        if !saida.status.success() {
            return Err(AudioError::Command {
                tool: "wpctl",
                message: String::from_utf8_lossy(&saida.stderr).trim().to_string(),
            });
        }
        Ok(())
    }

    /// Para o processo sem mexer nos padrões. Usado antes de reiniciar.
    fn parar_pipeline_sem_padrao(&mut self, lado: Lado) {
        let base = self.pipeline(lado).base;
        let p = self.pipeline_mut(lado);
        if let Some(mut filho) = p.child.take() {
            let _ = filho.kill();
            let _ = filho.wait();
        }
        p.conf_text = None;
        p.target = None;
        let _ = fs::remove_file(self.dir.join(format!("{base}.pid")));
    }

    fn derrubar_processos(&mut self) {
        self.parar_pipeline_sem_padrao(Lado::Saida);
        self.parar_pipeline_sem_padrao(Lado::Entrada);
    }

    /// Detecta filhos que terminaram sozinhos e restaura o padrão se ele ainda apontar para eles.
    fn verificar_filhos(&mut self) {
        for lado in [Lado::Saida, Lado::Entrada] {
            let morreu = match self.pipeline_mut(lado).child.as_mut() {
                Some(filho) => match filho.try_wait() {
                    Ok(Some(st)) => Some(format!("código {st}")),
                    _ => None,
                },
                None => None,
            };
            if let Some(motivo) = morreu {
                self.parar_pipeline_sem_padrao(lado);
                let nome = if lado == Lado::Saida {
                    "de saída"
                } else {
                    "do microfone"
                };
                self.last_error = Some(format!("O processo de áudio {nome} terminou ({motivo})."));
                if let Ok(d) = discover() {
                    self.restaurar_padrao(lado, &d);
                }
            }
        }
    }

    /// Restaura o padrão de um lado, se ele ainda aponta para o nó do RustVoltage.
    fn restaurar_padrao(&mut self, lado: Lado, devices: &AudioDevices) {
        let atual = match lado {
            Lado::Saida => devices.raw_default_sink.as_deref(),
            Lado::Entrada => devices.raw_default_source.as_deref(),
        };
        if atual != Some(lado.nome_no()) {
            return;
        }
        let mut state = self.ler_estado();
        let anterior = match lado {
            Lado::Saida => state.prev_sink.take(),
            Lado::Entrada => state.prev_source.take(),
        };
        let lista = match lado {
            Lado::Saida => &devices.sinks,
            Lado::Entrada => &devices.sources,
        };
        // O nome salvo é restaurado mesmo que o dispositivo esteja desconectado (é o que o usuário
        // tinha configurado). Sem nome salvo, cai no primeiro físico, para o som não ficar mudo.
        let destino = anterior.or_else(|| lista.first().map(|d| d.name.clone()));
        if let Some(nome) = destino {
            let chave = match lado {
                Lado::Saida => "default.configured.audio.sink",
                Lado::Entrada => "default.configured.audio.source",
            };
            let valor = format!("{{\"name\":\"{nome}\"}}");
            let _ = Command::new("pw-metadata")
                .args(["-n", "default", "0", chave, &valor, "Spa:String:JSON"])
                .output();
        }
        let _ = self.gravar_estado(&state);
    }

    fn restaurar_padroes(&mut self, devices: &AudioDevices) {
        self.restaurar_padrao(Lado::Saida, devices);
        self.restaurar_padrao(Lado::Entrada, devices);
    }

    /// Mata processos de execuções anteriores (PID em `*.pid`) se a linha de comando ainda
    /// contém o arquivo de configuração deles dentro deste diretório.
    fn encerrar_orfaos(&mut self) {
        for base in ["output", "mic"] {
            let pid_path = self.dir.join(format!("{base}.pid"));
            let Ok(texto) = fs::read_to_string(&pid_path) else {
                continue;
            };
            if let Ok(pid) = texto.trim().parse::<u32>() {
                let conf = self.dir.join(format!("{base}.conf"));
                let cmdline = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let alvo = conf.to_string_lossy();
                let eh_nosso = String::from_utf8_lossy(&cmdline).contains(alvo.as_ref());
                if eh_nosso {
                    let _ = Command::new("kill")
                        .args(["-TERM", &pid.to_string()])
                        .status();
                }
            }
            let _ = fs::remove_file(pid_path);
        }
    }

    fn ler_estado(&self) -> State {
        fs::read_to_string(self.dir.join("state.toml"))
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn gravar_estado(&self, estado: &State) -> Result<(), AudioError> {
        fs::create_dir_all(&self.dir).map_err(|source| AudioError::Io {
            path: self.dir.clone(),
            source,
        })?;
        let caminho = self.dir.join("state.toml");
        let texto = toml::to_string(estado).map_err(|e| AudioError::Parse(e.to_string()))?;
        fs::write(&caminho, texto).map_err(|source| AudioError::Io {
            path: caminho,
            source,
        })
    }

    fn pipeline(&self, lado: Lado) -> &Pipeline {
        match lado {
            Lado::Saida => &self.saida,
            Lado::Entrada => &self.entrada,
        }
    }

    fn pipeline_mut(&mut self, lado: Lado) -> &mut Pipeline {
        match lado {
            Lado::Saida => &mut self.saida,
            Lado::Entrada => &mut self.entrada,
        }
    }

    fn status_com(&self) -> AudioStatus {
        AudioStatus {
            pipewire_running: true,
            engine_running: self.saida.child.is_some() || self.entrada.child.is_some(),
            output_running: self.saida.child.is_some(),
            input_running: self.entrada.child.is_some(),
            output_target: self.saida.child.as_ref().and(self.saida.target.clone()),
            input_target: self.entrada.child.as_ref().and(self.entrada.target.clone()),
            last_error: self.last_error.clone(),
        }
    }

    fn status_sem_pipewire(&self) -> AudioStatus {
        AudioStatus {
            pipewire_running: false,
            engine_running: false,
            output_running: false,
            input_running: false,
            output_target: None,
            input_target: None,
            last_error: self.last_error.clone(),
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Os dois lados do sistema de áudio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lado {
    Saida,
    Entrada,
}

impl Lado {
    fn nome_no(self) -> &'static str {
        match self {
            Lado::Saida => OUTPUT_SINK_NAME,
            Lado::Entrada => MIC_SOURCE_NAME,
        }
    }
}

/// Escolhe o dispositivo físico de destino: o pedido (que deve existir), o padrão atual, o padrão
/// anterior guardado, o primeiro do tipo esperado e, por último, o primeiro da lista.
fn resolver_alvo(
    pedido: Option<&str>,
    lista: &[super::discovery::AudioDevice],
    padrao: Option<&str>,
    anterior: Option<&str>,
    tipo: super::discovery::DeviceKind,
) -> Result<String, AudioError> {
    if let Some(nome) = pedido {
        return if lista.iter().any(|d| d.name == nome) {
            Ok(nome.to_string())
        } else {
            Err(AudioError::DeviceMissing(nome.to_string()))
        };
    }
    let existe = |n: &str| lista.iter().any(|d| d.name == n) && !e_virtual(n);
    if let Some(n) = padrao.filter(|n| existe(n)) {
        return Ok(n.to_string());
    }
    if let Some(n) = anterior.filter(|n| existe(n)) {
        return Ok(n.to_string());
    }
    if let Some(d) = lista.iter().find(|d| d.kind == tipo) {
        return Ok(d.name.clone());
    }
    lista.first().map(|d| d.name.clone()).ok_or_else(|| {
        AudioError::DeviceMissing("nenhum dispositivo de áudio físico encontrado".into())
    })
}

/// Espera até 5 s pelo nó `name` aparecer no PipeWire. Devolve o id.
fn esperar_no(name: &str) -> Option<u32> {
    let limite = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(id) = pw_dump().ok().and_then(|json| node_id_in(&json, name)) {
            return Some(id);
        }
        if Instant::now() >= limite {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
