//! Bandeja do sistema (StatusNotifierItem, via ksni). O Noctalia expõe o watcher.
//!
//! A bandeja não mexe em nada sozinha: cada item manda um `Cmd` para o controlador, que é
//! quem sabe como aplicar. O estado mostrado (bateria, perfil, modo) vem do controlador.
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use ksni::menu::{MenuItem, RadioGroup, RadioItem, StandardItem, SubMenu};
use ksni::{Category, Status, ToolTip, Tray};
use rv_core::power::PowerProfile;
use tokio::sync::mpsc::UnboundedSender;

use crate::controller::{Cmd, Visibilidade};
use crate::convert::Idioma;
use crate::model::Janela;

/// Estado resumido que o controlador publica na bandeja.
#[derive(Clone, Debug, Default)]
pub struct EstadoBandeja {
    pub idioma: Idioma,
    /// Porcentagem da bateria, -1 quando não há bateria.
    pub percentual: i32,
    pub carregando: bool,
    pub perfil: Option<PowerProfile>,
    /// Há power-profiles-daemon (os itens de perfil de energia só funcionam com ele).
    pub perfil_ppd: bool,
    pub modos_carga: Vec<String>,
    pub modo_atual: Option<String>,
    pub viagem_ativa: bool,
    /// (id, nome) dos perfis do usuário.
    pub perfis: Vec<(String, String)>,
    pub perfil_ativo: Option<String>,
    /// Helper respondendo: só então os itens de escrita funcionam.
    pub helper_ok: bool,
}

pub struct Bandeja {
    cmd: UnboundedSender<Cmd>,
    visibilidade: Arc<Visibilidade>,
    pub estado: EstadoBandeja,
}

impl Bandeja {
    pub fn novo(cmd: UnboundedSender<Cmd>, visibilidade: Arc<Visibilidade>) -> Self {
        Self {
            cmd,
            visibilidade,
            estado: EstadoBandeja::default(),
        }
    }

    fn enviar(&self, cmd: Cmd) {
        let _ = self.cmd.send(cmd);
    }
}

/// Ícone "rustvoltage" quando o tema o tem; senão um ícone de bateria do tema.
fn icone() -> &'static str {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share"));
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_DIRS") {
        dirs.extend(std::env::split_paths(&xdg));
    }
    let achou = dirs.iter().any(|d| {
        d.join("icons/hicolor/scalable/apps/rustvoltage.svg")
            .is_file()
            || d.join("icons/hicolor/256x256/apps/rustvoltage.png")
                .is_file()
    });
    if achou { "rustvoltage" } else { "battery" }
}

fn perfis_energia() -> [PowerProfile; 3] {
    [
        PowerProfile::PowerSaver,
        PowerProfile::Balanced,
        PowerProfile::Performance,
    ]
}

impl Tray for Bandeja {
    fn id(&self) -> String {
        "org.rustvoltage.App".into()
    }

    fn title(&self) -> String {
        "RustVoltage".into()
    }

    fn category(&self) -> Category {
        Category::Hardware
    }

    fn status(&self) -> Status {
        Status::Active
    }

    fn icon_name(&self) -> String {
        icone().into()
    }

    fn tool_tip(&self) -> ToolTip {
        let e = &self.estado;
        let idioma = e.idioma;
        let estado = if e.percentual < 0 {
            idioma.t("Sem bateria", "No battery").to_owned()
        } else if e.carregando {
            format!("{}% · {}", e.percentual, idioma.t("carregando", "charging"))
        } else {
            format!(
                "{}% · {}",
                e.percentual,
                idioma.t("na bateria", "on battery")
            )
        };
        ToolTip {
            icon_name: String::new(),
            icon_pixmap: Vec::new(),
            title: "RustVoltage".into(),
            description: estado,
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.enviar(Cmd::Janela(Janela::Alternar));
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let e = &self.estado;
        let idioma = e.idioma;
        let visivel = self.visibilidade.visivel.load(Ordering::Relaxed);

        let mostrar = if visivel {
            idioma.t("Ocultar janela", "Hide window")
        } else {
            idioma.t("Mostrar janela", "Show window")
        };

        let nomes_energia = [
            idioma.t("Economia", "Power saver"),
            idioma.t("Equilibrado", "Balanced"),
            idioma.t("Desempenho", "Performance"),
        ];
        let selecionado_energia = e
            .perfil
            .and_then(|p| perfis_energia().iter().position(|x| *x == p))
            .unwrap_or(1);
        let opcoes_energia: Vec<RadioItem> = nomes_energia
            .iter()
            .map(|n| RadioItem {
                label: (*n).to_owned(),
                enabled: e.perfil_ppd,
                ..Default::default()
            })
            .collect();

        let mut itens: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: mostrar.into(),
                activate: Box::new(|b: &mut Bandeja| b.enviar(Cmd::Janela(Janela::Alternar))),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            SubMenu {
                label: idioma.t("Perfil de energia", "Power profile").into(),
                enabled: e.perfil_ppd,
                submenu: vec![
                    RadioGroup {
                        selected: selecionado_energia,
                        select: Box::new(|b: &mut Bandeja, i| {
                            if let Some(p) = perfis_energia().get(i) {
                                b.enviar(Cmd::PerfilEnergia(*p));
                            }
                        }),
                        options: opcoes_energia,
                    }
                    .into(),
                ],
                ..Default::default()
            }
            .into(),
        ];

        if !e.modos_carga.is_empty() {
            let opcoes: Vec<RadioItem> = e
                .modos_carga
                .iter()
                .map(|m| RadioItem {
                    label: rotulo_modo(m, idioma).into(),
                    enabled: e.helper_ok,
                    ..Default::default()
                })
                .collect();
            let selecionado = e
                .modo_atual
                .as_ref()
                .and_then(|m| e.modos_carga.iter().position(|x| x == m))
                .unwrap_or(0);
            itens.push(
                SubMenu {
                    label: idioma.t("Modo de carga", "Charge mode").into(),
                    enabled: e.helper_ok,
                    submenu: vec![
                        RadioGroup {
                            selected: selecionado,
                            select: Box::new(|b: &mut Bandeja, i| {
                                if let Some(modo) = b.estado.modos_carga.get(i).cloned() {
                                    b.enviar(Cmd::ModoCarga(modo));
                                }
                            }),
                            options: opcoes,
                        }
                        .into(),
                    ],
                    ..Default::default()
                }
                .into(),
            );
        }

        if e.viagem_ativa {
            itens.push(
                StandardItem {
                    label: idioma
                        .t("Cancelar modo viagem", "Cancel travel mode")
                        .into(),
                    enabled: e.helper_ok,
                    activate: Box::new(|b: &mut Bandeja| b.enviar(Cmd::CancelarViagem)),
                    ..Default::default()
                }
                .into(),
            );
        } else {
            itens.push(
                StandardItem {
                    label: idioma
                        .t("Modo viagem (até encher)", "Travel mode (until full)")
                        .into(),
                    enabled: e.helper_ok,
                    activate: Box::new(|b: &mut Bandeja| {
                        b.enviar(Cmd::Viagem {
                            ate_encher: true,
                            horas: 0,
                        })
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        if !e.perfis.is_empty() {
            let perfis: Vec<MenuItem<Self>> = e
                .perfis
                .iter()
                .map(|(id, nome)| {
                    let ativo = e.perfil_ativo.as_deref() == Some(id.as_str());
                    let id = id.clone();
                    StandardItem {
                        label: if ativo {
                            format!("• {nome}")
                        } else {
                            nome.clone()
                        },
                        activate: Box::new(move |b: &mut Bandeja| {
                            b.enviar(Cmd::PerfilAtivar(id.clone()))
                        }),
                        ..Default::default()
                    }
                    .into()
                })
                .collect();
            itens.push(
                SubMenu {
                    label: idioma.t("Perfis do usuário", "User profiles").into(),
                    submenu: perfis,
                    ..Default::default()
                }
                .into(),
            );
        }

        itens.push(MenuItem::Separator);
        itens.push(
            StandardItem {
                label: idioma.t("Sair", "Quit").into(),
                activate: Box::new(|b: &mut Bandeja| b.enviar(Cmd::Janela(Janela::Sair))),
                ..Default::default()
            }
            .into(),
        );
        itens
    }
}

fn rotulo_modo(modo: &str, idioma: Idioma) -> &str {
    match modo {
        "Fast" => idioma.t("Carga rápida", "Fast charge"),
        "Standard" => idioma.t("Padrão", "Standard"),
        "Long_Life" => idioma.t("Longa vida", "Long life"),
        outro => outro,
    }
}

/// Cria a bandeja. `None` quando não há host SNI (o app segue sem ela).
pub async fn iniciar(
    cmd: UnboundedSender<Cmd>,
    visibilidade: Arc<Visibilidade>,
) -> Option<ksni::Handle<Bandeja>> {
    use ksni::TrayMethods;
    match Bandeja::novo(cmd, visibilidade).spawn().await {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::warn!(erro = %e, "sem bandeja (host StatusNotifier indisponível)");
            None
        }
    }
}
