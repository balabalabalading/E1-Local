using Microsoft.Win32;
using System;
using System.Threading;
using System.Windows;
using Forms = System.Windows.Forms;

namespace E1Local;

public partial class App : Application
{
    private EventWaitHandle? activation;
    private RegisteredWaitHandle? registration;
    private Forms.NotifyIcon? tray;
    private Native? runtime;
    private MainWindow? shell;
    private bool quitting;
    private bool locked;
    private bool sleeping;

    protected override void OnStartup(StartupEventArgs args)
    {
        base.OnStartup(args);
        activation = new EventWaitHandle(false, EventResetMode.AutoReset, @"Local\E1Local.Activate", out bool first);
        if (!first)
        {
            activation.Set();
            Shutdown();
            return;
        }

        string state = "本机运行时已就绪";
        try { runtime = new Native(); }
        catch (DllNotFoundException) { state = "缺少运行时，请重新安装应用。"; }
        catch (Exception ex) when (ex is EntryPointNotFoundException or BadImageFormatException
            or System.IO.InvalidDataException or System.Text.Json.JsonException)
        { state = "运行时版本不兼容，请重新安装应用。"; }

        shell = new MainWindow(runtime is null ? null : runtime.Diagnose, state);
        MainWindow = shell;
        shell.Closing += (_, e) =>
        {
            if (quitting) return;
            e.Cancel = true;
            shell.Hide();
        };
        var menu = new Forms.ContextMenuStrip();
        menu.Items.Add("打开 E1 Local", null, (_, _) => Reveal());
        menu.Items.Add("退出", null, (_, _) => Quit());
        tray = new Forms.NotifyIcon
        {
            Icon = System.Drawing.SystemIcons.Application,
            Text = "E1 Local",
            ContextMenuStrip = menu,
            Visible = true
        };
        tray.DoubleClick += (_, _) => Reveal();
        registration = ThreadPool.RegisterWaitForSingleObject(activation,
            (_, _) => Dispatcher.InvokeAsync(Reveal), null, Timeout.Infinite, false);
        SystemEvents.PowerModeChanged += PowerChanged;
        SystemEvents.SessionSwitch += SessionChanged;
        runtime?.Watch(() => Dispatcher.InvokeAsync(Refresh));
        Reveal();
    }

    private void Refresh()
    {
        if (quitting || runtime == null) return;
        try { shell?.SetBusy(runtime.ReadStatus().Busy); }
        catch (Exception) { shell?.Disconnect(); }
    }

    private void Reveal()
    {
        if (quitting || shell == null) return;
        shell.Show();
        if (shell.WindowState == WindowState.Minimized) shell.WindowState = WindowState.Normal;
        shell.Activate();
    }

    private void PowerChanged(object sender, PowerModeChangedEventArgs e)
    {
        if (e.Mode is PowerModes.Suspend or PowerModes.Resume)
            Dispatcher.InvokeAsync(() => { sleeping = e.Mode == PowerModes.Suspend; UpdateInputs(); });
    }

    private void SessionChanged(object sender, SessionSwitchEventArgs e)
    {
        if (e.Reason is SessionSwitchReason.SessionLock or SessionSwitchReason.SessionUnlock)
            Dispatcher.InvokeAsync(() => { locked = e.Reason == SessionSwitchReason.SessionLock; UpdateInputs(); });
    }

    private void UpdateInputs()
    {
        if (quitting) return;
        try { runtime?.Send(locked || sleeping ? Command.SuspendInputs : Command.ResumeInputs); }
        catch (Exception) { shell?.Disconnect(); }
    }

    private void Quit()
    {
        if (quitting) return;
        quitting = true;
        Shutdown();
    }

    protected override void OnSessionEnding(SessionEndingCancelEventArgs e)
    {
        quitting = true;
        base.OnSessionEnding(e);
    }

    protected override void OnExit(ExitEventArgs e)
    {
        quitting = true;
        if (tray != null)
        {
            SystemEvents.PowerModeChanged -= PowerChanged;
            SystemEvents.SessionSwitch -= SessionChanged;
            tray.Visible = false;
            tray.ContextMenuStrip?.Dispose();
            tray.Dispose();
        }
        registration?.Unregister(null);
        runtime?.Watch(null);
        try { runtime?.Send(Command.Shutdown); }
        catch (Exception) { /* The runtime may be unavailable during Windows shutdown. */ }
        activation?.Dispose();
        base.OnExit(e);
    }
}
