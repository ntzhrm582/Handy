use clap::Parser;

#[derive(Parser, Debug, Clone, Default)]
#[command(name = "handy", about = "Handy - Speech to Text")]
pub struct CliArgs {
    /// Start with the main window hidden
    #[arg(long)]
    pub start_hidden: bool,

    /// Disable the system tray icon
    #[arg(long)]
    pub no_tray: bool,

    /// Toggle transcription on/off (sent to the running instance, or starts
    /// recording once Handy has launched)
    #[arg(long)]
    pub toggle_transcription: bool,

    /// Cancel the current operation (sent to the running instance; does
    /// nothing if Handy isn't running yet)
    #[arg(long)]
    pub cancel: bool,

    /// Run the local model for the app that started this
    #[arg(long, hide = true)]
    pub local_worker: Option<std::path::PathBuf>,

    /// Keep the local model off the graphics card
    #[arg(long, hide = true)]
    pub cpu_only: bool,

    /// Check the recording overlay on this screen, then quit
    #[cfg(debug_assertions)]
    #[arg(long)]
    pub check_overlay: bool,

    /// Enable debug mode with verbose logging
    #[arg(long)]
    pub debug: bool,
}
