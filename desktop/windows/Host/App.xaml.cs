using Microsoft.Win32;
using System;
using System.Threading;
using System.Threading.Tasks;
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
    private bool paused;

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

        shell = new MainWindow(runtime is null ? null : runtime.Diagnose, state,
            runtime is null ? null : runtime.Execute);
        MainWindow = shell;
        shell.Closing += (_, e) =>
        {
            if (quitting) return;
            e.Cancel = true;
            shell.Hide();
        };
        var menu = new Forms.ContextMenuStrip();
        menu.Items.Add("打开 E1 Local", null, (_, _) => Reveal());
        if (runtime != null)
        {
            menu.Items.Add("停止传音并关闭待命", null, async (_, _) => await shell.StopVoice());
            menu.Items.Add("关闭按键接管", null, async (_, _) => await shell.StopKeys());
        }
        menu.Items.Add("退出", null, (_, _) => Quit());
        tray = new Forms.NotifyIcon
        {
            Icon = System.Drawing.SystemIcons.Application,
            Text = "E1 Local",
            ContextMenuStrip = menu,
            Visible = true
        };
        tray.DoubleClick += (_, _) => Reveal();
        shell.TrayInfo = info => {
            if (!quitting) tray.Text = "E1 Local · " + info;
        };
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
        shell?.Notify();
    }

    private void Reveal()
    {
        if (quitting || shell == null) return;
        var opening = !shell.IsVisible;
        shell.Show();
        if (shell.WindowState == WindowState.Minimized) shell.WindowState = WindowState.Normal;
        shell.Activate();
        if (opening && !paused) _ = shell.OpenWorkspace();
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
        if (quitting || paused == (locked || sleeping)) return;
        paused = locked || sleeping;
        try
        {
            runtime?.Send(paused ? Command.SuspendInputs : Command.ResumeInputs);
            if (paused) shell?.InputStateChanged(true);
            else if (shell != null) _ = shell.Resume();
        }
        catch (Exception) { shell?.Disconnect(); }
    }

    private async void Quit()
    {
        if (quitting) return;
        if (shell?.Maintaining == true)
        {
            Reveal();
            MessageBox.Show(shell, "请保持 USB 连接，等待当前维护操作结束后再退出。", "设备维护中");
            return;
        }
        quitting = true;
        shell?.BeginShutdown();
        try
        {
            runtime?.Send(Command.Shutdown);
            // Let the native worker release held shortcuts and close its sockets.
            // A verified file copy must also finish cleaning up its staging file.
            while (shell?.WritingFiles == true || runtime?.ReadStatus().Busy == true)
                await Task.Delay(50);
        }
        catch (Exception) { /* OnExit retries the idempotent close. */ }
        Shutdown();
    }

    protected override void OnSessionEnding(SessionEndingCancelEventArgs e)
    {
        quitting = true;
        shell?.BeginShutdown();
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
