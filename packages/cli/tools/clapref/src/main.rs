use clap::{builder::PossibleValuesParser, value_parser, Arg, ArgAction, ArgGroup, Command};

fn spec_a() -> Command {
    Command::new("tool").bin_name("tool")
        .version("1.2.3")
        .about("A tool")
        .color(clap::ColorChoice::Never)
        .arg(Arg::new("model").long("model").short('m').value_name("MODEL").help("Model."))
        .arg(Arg::new("top_k").long("top-k").value_name("N").value_parser(value_parser!(u32).range(1..=100)).help("Top-k."))
        .arg(Arg::new("temp").long("temp").value_name("T").value_parser(|s: &str| -> Result<f64, String> {
            let v: f64 = s.parse().map_err(|_| "invalid float literal".to_string())?;
            if (0.0..=2.0).contains(&v) { Ok(v) } else { Err(format!("{v} is not in 0..=2")) }
        }).help("Temperature."))
        .arg(Arg::new("mode").long("mode").value_name("MODE").value_parser(PossibleValuesParser::new(["fast", "slow", "balanced"])).help("Mode."))
        .arg(Arg::new("level").long("level").value_name("L").allow_negative_numbers(true).value_parser(value_parser!(i64).range(-5..=5)).help("Level."))
        .arg(Arg::new("hy").long("hy").value_name("X").allow_hyphen_values(true).help("Hyphen ok."))
        .arg(Arg::new("verbose").long("verbose").short('v').action(ArgAction::SetTrue).help("Verbose."))
        .arg(Arg::new("quiet").long("quiet").short('q').action(ArgAction::SetTrue).conflicts_with("verbose").help("Quiet."))
        .arg(Arg::new("out").long("out").value_name("PATH").requires("format").help("Output."))
        .arg(Arg::new("format").long("format").value_name("FORMAT").value_parser(PossibleValuesParser::new(["json", "text"])).help("Format."))
        .arg(Arg::new("pos").value_name("FILES").num_args(1..).help("Inputs."))
}

fn spec_b() -> Command {
    Command::new("tool").bin_name("tool")
        .version("1.2.3")
        .about("A tool")
        .color(clap::ColorChoice::Never)
        .arg(Arg::new("verbose").long("verbose").short('v').action(ArgAction::SetTrue).help("Verbose."))
        .arg(Arg::new("build").long("build").action(ArgAction::SetTrue).help("Build."))
        .arg(Arg::new("run").long("run").action(ArgAction::SetTrue).help("Run."))
        .arg(Arg::new("name").long("name").value_name("NAME").help("Name."))
        .arg(Arg::new("input").value_name("INPUT").required(true).help("Input."))
        .group(ArgGroup::new("action").args(["build", "run"]).required(true))
}

fn spec_c() -> Command {
    Command::new("tool").bin_name("tool").version("1.2.3").about("A tool").color(clap::ColorChoice::Never)
        .arg(Arg::new("verbose").long("verbose").short('v').action(ArgAction::SetTrue).help("Verbose."))
        .arg(Arg::new("quiet").long("quiet").short('q').action(ArgAction::SetTrue).conflicts_with("verbose").help("Quiet."))
        .arg(Arg::new("must").long("must").value_name("X").required(true).help("Must."))
        .arg(Arg::new("cfg").long("cfg").value_name("C").requires("must").help("Cfg."))
        .arg(Arg::new("path").value_name("PATH").help("Path."))
}

fn spec_d() -> Command {
    Command::new("tool").bin_name("tool").version("1.2.3").about("A tool").color(clap::ColorChoice::Never)
        .arg(Arg::new("verbose").long("verbose").short('v').action(ArgAction::SetTrue).help("Verbose."))
        .arg(Arg::new("path").value_name("PATH").help("Path."))
        .arg(Arg::new("files").value_name("FILES").num_args(1..).help("Files."))
}

fn spec_e() -> Command {
    Command::new("tool").bin_name("tool").version("1.2.3").about("A tool").color(clap::ColorChoice::Never)
        .arg(Arg::new("verbose").long("verbose").short('v').action(ArgAction::SetTrue).help("Verbose."))
        .arg(Arg::new("must").long("must").value_name("X").required(true).help("Must."))
}

fn spec_f() -> Command {
    Command::new("tool").bin_name("tool").version("1.2.3").about("A tool").color(clap::ColorChoice::Never)
        .arg(Arg::new("must").long("must").value_name("X").required(true).help("Must."))
}

fn spec_g() -> Command {
    Command::new("tool").bin_name("tool").version("1.2.3").about("A tool").long_about("A tool.\n\nLong.").color(clap::ColorChoice::Never)
        .arg(Arg::new("alpha").long("alpha").short('a').value_name("ALPHA").visible_alias("alp").alias("al").help("Alpha's [value]: $HOME"))
        .arg(Arg::new("beta").long("beta").short('b').action(ArgAction::SetTrue).conflicts_with("alpha").help("Beta flag"))
        .arg(Arg::new("count").short('c').action(ArgAction::Count).help("Count."))
        .arg(Arg::new("delta").long("delta").value_name("D").action(ArgAction::Append).value_delimiter(',').help("Delta."))
        .arg(Arg::new("eps").long("eps").value_name("E").num_args(0..=1).default_missing_value("1").help("Eps."))
        .arg(Arg::new("ghost").long("ghost").action(ArgAction::SetTrue).hide(true).help("Ghost."))
        .arg(Arg::new("mode").long("mode").value_name("MODE").value_parser(PossibleValuesParser::new(["fast", "slow"])).help("Mode."))
        .arg(Arg::new("plain").long("plain").action(ArgAction::SetTrue))
        .arg(Arg::new("vis").long("vis").action(ArgAction::SetTrue).visible_alias("visible").help("Vis."))
        .arg(Arg::new("src").value_name("SRC").required(true).help("Source."))
        .arg(Arg::new("rest").value_name("REST").num_args(1..).value_parser(PossibleValuesParser::new(["x", "y"])).help("Rest."))
}

fn main() {
    let which = std::env::var("SPEC").unwrap_or("a".into());
    let cmd = match which.as_str() { "b" => spec_b(), "c" => spec_c(), "d" => spec_d(), "e" => spec_e(), "f" => spec_f(), "g" => spec_g(), _ => spec_a() };
    if let Ok(sh) = std::env::var("COMPLETE") {
        let mut cmd = cmd;
        let shell: clap_complete::Shell = sh.parse().unwrap();
        clap_complete::generate(shell, &mut cmd, "tool", &mut std::io::stdout());
        return;
    }
    match cmd.try_get_matches() {
        Ok(_) => println!("OK"),
        Err(e) => {
            let code = e.exit_code();
            let s = e.render().to_string();
            print!("{}", s);
            std::process::exit(code);
        }
    }
}
