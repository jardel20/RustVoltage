//! Teste de compatibilidade: o servidor `rv-helper` é exercitado pelo `HelperProxy`
//! de `rv-dbus`, num `dbus-daemon` privado (barramento de sessão de teste). O sysfs
//! é uma árvore temporária; nada é escrito em /sys.

use std::fs;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rv_dbus::{HelperProxy, SettingKey};
use rv_helper::authz::Fixed;
use rv_helper::sysfs::Layout;
use rv_helper::{Config, Engine, serve};
use zbus::proxy::CacheProperties;

const ERR_NOT_AUTHORIZED: &str = "org.rustvoltage.Helper1.Error.NotAuthorized";
const ERR_INVALID_VALUE: &str = "org.rustvoltage.Helper1.Error.InvalidValue";
const ERR_UNSUPPORTED: &str = "org.rustvoltage.Helper1.Error.Unsupported";

/// Monta uma árvore sysfs falsa com o layout do Yoga 7 (IdeaPad) e decoys que
/// não devem ser usados: `module/` no driver, `AC/` em power_supply.
fn build_tree(root: &Path, with_pstate: bool) {
    let drv = root.join("sys/bus/platform/drivers/ideapad_acpi");
    let dev = root.join("sys/devices/platform/VPC2004:00");
    fs::create_dir_all(&drv).unwrap();
    fs::create_dir_all(&dev).unwrap();
    symlink(&dev, drv.join("VPC2004:00")).unwrap();
    fs::create_dir_all(drv.join("module")).unwrap();
    fs::write(drv.join("bind"), "").unwrap();
    for (attr, value) in [
        ("conservation_mode", "1"),
        ("fn_lock", "0"),
        ("camera_power", "1"),
        ("usb_charging", "1"),
        ("fan_mode", "1"),
    ] {
        fs::write(dev.join(attr), value).unwrap();
    }

    let power = root.join("sys/class/power_supply");
    for bat in ["BAT0", "BAT1"] {
        let dir = power.join(bat);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("charge_types"), "Fast Standard [Long_Life]\n").unwrap();
        fs::write(dir.join("capacity"), "50\n").unwrap();
        fs::write(dir.join("status"), "Discharging\n").unwrap();
    }
    fs::create_dir_all(power.join("AC")).unwrap();
    fs::write(power.join("AC/online"), "1\n").unwrap();

    let cpu = root.join("sys/devices/system/cpu");
    for policy in ["policy0", "policy1"] {
        let dir = cpu.join("cpufreq").join(policy);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("energy_performance_preference"),
            "balance_performance\n",
        )
        .unwrap();
    }
    if with_pstate {
        let dir = cpu.join("intel_pstate");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("no_turbo"), "0\n").unwrap();
        fs::write(dir.join("max_perf_pct"), "100\n").unwrap();
    }
}

fn agora() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap().trim().to_owned()
}

fn bat(root: &Path, name: &str, file: &str) -> PathBuf {
    root.join("sys/class/power_supply").join(name).join(file)
}

/// Um `dbus-daemon --nofork` com configuração mínima, em socket próprio.
struct Bus {
    child: Child,
    address: String,
    _dir: tempfile::TempDir,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_bus() -> Bus {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("bus.sock");
    let conf = dir.path().join("bus.conf");
    fs::write(
        &conf,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <listen>unix:path={}</listen>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow receive_sender="*"/>
    <allow own="*"/>
  </policy>
</busconfig>"#,
            sock.display()
        ),
    )
    .unwrap();
    let child = Command::new("dbus-daemon")
        .arg("--nofork")
        .arg(format!("--config-file={}", conf.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("dbus-daemon não encontrado no PATH (rode dentro de `nix develop`)");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < deadline, "dbus-daemon não criou o socket");
        std::thread::sleep(Duration::from_millis(20));
    }
    Bus {
        child,
        address: format!("unix:path={}", sock.display()),
        _dir: dir,
    }
}

struct Harness {
    engine: Arc<Engine>,
    client: zbus::Connection,
    proxy: HelperProxy<'static>,
    _server: zbus::Connection,
    _bus: Bus,
}

/// Sobe o servidor e um cliente no mesmo barramento privado.
async fn harness(root: &Path, state: &Path, authorized: bool) -> Harness {
    let bus = spawn_bus();
    let engine = Engine::new(
        &Config {
            sysfs_root: root.to_path_buf(),
            state_dir: state.to_path_buf(),
        },
        Arc::new(Fixed(authorized)),
    )
    .unwrap();
    let server = serve(
        zbus::connection::Builder::address(bus.address.as_str()),
        Arc::clone(&engine),
    )
    .await
    .expect("servidor sobe no barramento");
    let client = zbus::connection::Builder::address(bus.address.as_str())
        .build()
        .await
        .expect("cliente conecta");
    let proxy = HelperProxy::builder(&client)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .expect("proxy de rv-dbus");
    Harness {
        engine,
        client,
        proxy,
        _server: server,
        _bus: bus,
    }
}

fn error_name(err: &zbus::Error) -> String {
    match err {
        zbus::Error::MethodError(name, _, _) => name.to_string(),
        outro => panic!("esperava erro D-Bus, veio: {outro:?}"),
    }
}

#[tokio::test]
async fn capacidades_get_e_versao() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    build_tree(root.path(), true);
    let h = harness(root.path(), state.path(), true).await;

    let mut caps = h.proxy.capabilities().await.unwrap();
    caps.sort();
    let mut esperado: Vec<String> = SettingKey::ALL
        .iter()
        .map(|k| k.as_str().to_owned())
        .collect();
    esperado.sort();
    assert_eq!(caps, esperado);

    assert_eq!(h.proxy.get("charge_type").await.unwrap(), "Long_Life");
    assert_eq!(h.proxy.get("fn_lock").await.unwrap(), "0");
    assert_eq!(h.proxy.get("cpu_epp").await.unwrap(), "balance_performance");
    assert_eq!(h.proxy.version().await.unwrap(), rv_helper::VERSION);
    assert_eq!(h.proxy.travel_mode_until().await.unwrap(), 0);
}

#[tokio::test]
async fn capacidades_omitem_o_que_nao_existe() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    build_tree(root.path(), false);
    let h = harness(root.path(), state.path(), true).await;

    let caps = h.proxy.capabilities().await.unwrap();
    assert!(
        !caps
            .iter()
            .any(|c| c == "cpu_no_turbo" || c == "cpu_max_perf_pct")
    );
    assert!(caps.iter().any(|c| c == "charge_type"));
    let err = h.proxy.get("cpu_no_turbo").await.unwrap_err();
    assert_eq!(error_name(&err), ERR_UNSUPPORTED);
}

#[tokio::test]
async fn set_grava_so_o_nome_em_todas_as_baterias_e_emite_sinal() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    build_tree(root.path(), true);
    let h = harness(root.path(), state.path(), true).await;

    let mut changes = h.proxy.receive_setting_changed().await.unwrap();
    h.proxy.set("charge_type", "fast").await.unwrap();

    assert_eq!(read(bat(root.path(), "BAT0", "charge_types")), "Fast");
    assert_eq!(read(bat(root.path(), "BAT1", "charge_types")), "Fast");

    let sinal = tokio::time::timeout(Duration::from_secs(5), changes.next())
        .await
        .expect("sinal chegou")
        .expect("stream aberto");
    let args = sinal.args().unwrap();
    assert_eq!(*args.key(), "charge_type");
    assert_eq!(*args.value(), "Fast");

    h.proxy.set("fn_lock", "on").await.unwrap();
    assert_eq!(
        read(root.path().join("sys/devices/platform/VPC2004:00/fn_lock")),
        "1"
    );

    let estado = fs::read_to_string(state.path().join("state.json")).unwrap();
    assert!(
        estado.contains("\"charge_type\": \"Fast\""),
        "estado: {estado}"
    );
    assert!(estado.contains("\"fn_lock\": \"1\""), "estado: {estado}");
}

#[tokio::test]
async fn valores_e_chaves_invalidas_nao_tocam_o_sysfs() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    build_tree(root.path(), true);
    let h = harness(root.path(), state.path(), true).await;

    let err = h.proxy.set("charge_type", "../../etc").await.unwrap_err();
    assert_eq!(error_name(&err), ERR_INVALID_VALUE);
    let err = h.proxy.set("cpu_max_perf_pct", "5").await.unwrap_err();
    assert_eq!(error_name(&err), ERR_INVALID_VALUE);
    let err = h.proxy.set("fan_mode", "9").await.unwrap_err();
    assert_eq!(error_name(&err), ERR_INVALID_VALUE);
    let err = h.proxy.set("../../etc/passwd", "1").await.unwrap_err();
    assert_eq!(error_name(&err), ERR_UNSUPPORTED);
    let err = h.proxy.get("../../etc/passwd").await.unwrap_err();
    assert_eq!(error_name(&err), ERR_UNSUPPORTED);

    assert_eq!(
        read(bat(root.path(), "BAT0", "charge_types")),
        "Fast Standard [Long_Life]"
    );
    assert!(!state.path().join("state.json").exists());
}

#[tokio::test]
async fn polkit_negado_deixa_o_dispositivo_intocado() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    build_tree(root.path(), true);
    let h = harness(root.path(), state.path(), false).await;

    let err = h.proxy.set("fn_lock", "1").await.unwrap_err();
    assert_eq!(error_name(&err), ERR_NOT_AUTHORIZED);
    let err = h.proxy.start_travel_mode(0).await.unwrap_err();
    assert_eq!(error_name(&err), ERR_NOT_AUTHORIZED);
    assert_eq!(
        read(root.path().join("sys/devices/platform/VPC2004:00/fn_lock")),
        "0"
    );
    assert_eq!(
        read(bat(root.path(), "BAT0", "charge_types")),
        "Fast Standard [Long_Life]"
    );
}

#[tokio::test]
async fn modo_viagem_ida_e_volta_com_estado_persistido() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    build_tree(root.path(), true);
    let h = harness(root.path(), state.path(), true).await;

    let cached = HelperProxy::new(&h.client).await.unwrap();
    let mut mudancas = cached.receive_travel_mode_until_changed().await;

    h.proxy.start_travel_mode(0).await.unwrap();
    assert_eq!(read(bat(root.path(), "BAT0", "charge_types")), "Standard");
    assert_eq!(h.proxy.travel_mode_until().await.unwrap(), u64::MAX);
    let trocou = tokio::time::timeout(Duration::from_secs(5), mudancas.next()).await;
    assert!(
        trocou.is_ok(),
        "PropertiesChanged de TravelModeUntil não chegou"
    );

    // Iniciar de novo não pode guardar "Standard" como modo anterior.
    h.proxy.start_travel_mode(2).await.unwrap();
    // Durante a viagem, escolher outro modo só muda o que será restaurado.
    h.proxy.set("charge_type", "Fast").await.unwrap();
    assert_eq!(read(bat(root.path(), "BAT0", "charge_types")), "Standard");
    let estado = fs::read_to_string(state.path().join("state.json")).unwrap();
    assert!(estado.contains("\"travel\""), "estado: {estado}");

    h.proxy.stop_travel_mode().await.unwrap();
    assert_eq!(read(bat(root.path(), "BAT0", "charge_types")), "Fast");
    assert_eq!(h.proxy.travel_mode_until().await.unwrap(), 0);
    let estado = fs::read_to_string(state.path().join("state.json")).unwrap();
    assert!(estado.contains("\"travel\": null"), "estado: {estado}");
}

#[tokio::test]
async fn modo_viagem_termina_quando_a_bateria_enche() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    build_tree(root.path(), true);
    let h = harness(root.path(), state.path(), true).await;

    h.proxy.start_travel_mode(0).await.unwrap();
    assert_eq!(read(bat(root.path(), "BAT0", "charge_types")), "Standard");

    fs::write(bat(root.path(), "BAT0", "capacity"), "100\n").unwrap();
    let parou = h.engine.travel_tick(agora()).await;
    assert!(parou, "a tarefa devia parar com a bateria cheia");
    assert_eq!(read(bat(root.path(), "BAT0", "charge_types")), "Long_Life");
    assert_eq!(h.proxy.travel_mode_until().await.unwrap(), 0);
}

#[tokio::test]
async fn estado_e_reaplicado_ao_reiniciar() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    build_tree(root.path(), true);
    {
        let h = harness(root.path(), state.path(), true).await;
        h.proxy.set("fn_lock", "1").await.unwrap();
        h.proxy.set("cpu_epp", "power").await.unwrap();
    }
    // Simula o firmware resetando o valor entre um boot e outro.
    fs::write(
        root.path().join("sys/devices/platform/VPC2004:00/fn_lock"),
        "0",
    )
    .unwrap();
    fs::write(
        root.path()
            .join("sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference"),
        "default",
    )
    .unwrap();

    let _h = harness(root.path(), state.path(), true).await;
    assert_eq!(
        read(root.path().join("sys/devices/platform/VPC2004:00/fn_lock")),
        "1"
    );
    assert_eq!(
        read(
            root.path()
                .join("sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference")
        ),
        "power"
    );
}

#[test]
fn caminhos_resolvidos_ficam_sob_a_raiz() {
    let root = tempfile::tempdir().unwrap();
    build_tree(root.path(), true);
    let layout = Layout::discover(root.path());
    for key in SettingKey::ALL {
        for file in layout.files(*key) {
            assert!(file.starts_with(root.path()), "{file:?} escapou da raiz");
        }
    }
    assert_eq!(layout.files(SettingKey::FnLock).len(), 1);
    assert!(layout.files(SettingKey::CpuEpp).len() == 2);
    // O decoy `module/` e o AC não podem ser escolhidos.
    assert!(layout.files(SettingKey::FnLock)[0].ends_with("VPC2004:00/fn_lock"));
}
