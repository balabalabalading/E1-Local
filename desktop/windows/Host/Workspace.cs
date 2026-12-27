using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using Microsoft.Win32;

namespace E1Local;

public partial class MainWindow
{
    private Func<object,Snapshot>? native;
    private Snapshot? state;
    private Preferences prefs = new();
    private readonly RefreshQueue refresh = new();
    private readonly DispatcherTimer timer = new();
    private readonly List<SyncedFile> pending = [];
    private CancellationTokenSource? delivery;
    private Connection? last;
    private ulong? revision;
    private bool working, paused, sampling, syncing;
    private bool cancelRequested;
    private string? planTicket;
    private sealed record UsbOption(string Name, string Title);
    private bool dirty;
    private int epoch;
    private long nextPrepare;
    private string? Setup => state?.Pairing.Setup;
    private bool Connected => Setup != null && last?.Recordings != null && revision.HasValue;
    private bool Busy => working || checking || paused || state?.Usb.Active == true
        || state?.Microphone.Active == true || state?.Archive.Active == true;
    private Folder? ArchiveFolder => Setup != null && prefs.ArchiveSetup == Setup ? prefs.Archive : null;
    private Folder? DropFolder => ArchiveFolder != null ? prefs.Drop : null;
    internal Action<string>? TrayInfo { get; set; }
    internal bool Maintaining => state?.Usb.Active == true || inspecting;
    internal bool WritingFiles => syncing || delivery != null;
    internal Task StopVoice() => Interrupt("micIdle");
    internal Task StopKeys() => Interrupt("keysOff");
    internal void BeginShutdown()
    {
        cancelRequested = true;
        InputStateChanged(true);
        delivery?.Cancel();
    }
    private bool inspecting;
    private const string ClockHelp = "仅在设备空闲且时差为 5 秒至 24 小时时校时。30 分钟内可在原服务进程中撤销。";

    private void BindWorkspace(Func<object, Snapshot>? execute, Preferences? settings)
    {
        native = execute;
        prefs = settings ?? Preferences.Load();
        timer.Tick += async (_, _) => { timer.Stop(); await Observe(); };
        PreviewKeyDown += EditKeyDown;
        PreviewKeyUp += EditKeyUp;
        Deactivated += (_, _) => EndEdit();
        IsVisibleChanged += (_, _) => { if (!IsVisible) EndEdit(); };
        UpdateControls();
        if (execute == null) Pages.SelectedItem = DiagnosisTab;
    }

    private void StopWorkspace()
    {
        ++epoch;
        timer.Stop();
        refresh.Clear();
        native = null;
        delivery?.Cancel();
        EndEdit();
        UpdateControls();
    }

    internal async Task OpenWorkspace()
    {
        if (native == null || paused || closed) return;
        if (Busy)
        {
            if (Setup != null) refresh.Request(Setup, ArchiveFolder?.Identity);
            return;
        }
        await Perform(async client =>
        {
            var version = epoch;
            var snapshot = await Task.Run(() => client(new { op = "snapshot" }));
            if (!Accept(version)) return;
            ShowState(snapshot);
            if (Setup != null) await ReadList(client);
        });
    }

    internal void InputStateChanged(bool suspend)
    {
        if (paused == suspend) return;
        paused = suspend;
        ++epoch;
        timer.Stop();
        EndEdit();
        refresh.Clear();
        ClearList();
        if (paused)
        {
            UsbActions.SelectedIndex = -1;
            Feedback.Text = "已暂停输入，解锁或唤醒后将重新连接。";
            TrayInfo?.Invoke("已暂停");
        }
        UpdateControls();
    }

    internal async Task Resume()
    {
        InputStateChanged(false);
        if (native == null) return;
        if (Setup != null) refresh.Request(Setup, ArchiveFolder?.Identity);
        if (Busy) { Notify(); return; }
        await OpenWorkspace();
    }

    private bool Accept(int version) => !closed && !paused && version == epoch && native != null;

    private void Schedule()
    {
        timer.Stop();
        if (closed || paused || native == null) return;
        if (!Busy && Setup != null && refresh.Take(Setup,ArchiveFolder?.Identity,false))
        {
            _ = Dispatcher.InvokeAsync(async () => await OpenWorkspace());
            return;
        }
        long delay;
        if (dirty) delay = 75;
        else if (syncing || state?.Usb.Active == true || state?.Archive.Active == true) delay = 350;
        else if (state?.Microphone.Active == true || state?.Keys is { Active:true, Listening:false }) delay = 600;
        else if (!Busy && state?.Microphone.Armed == true)
            delay = Math.Max(250, nextPrepare - Environment.TickCount64);
        else return;
        timer.Interval = TimeSpan.FromMilliseconds(delay);
        timer.Start();
    }

    internal void Notify()
    {
        dirty = true;
        if (!sampling) Schedule();
    }

    private async Task Observe()
    {
        if (native is not { } client || paused || closed || sampling) return;
        sampling = true;
        dirty = false;
        int version = epoch;
        try
        {
            var next = await Task.Run(() => client(new { op="snapshot" }));
            if (!Accept(version)) return;
            ShowState(next);
            if (!Busy && Setup is { } setup && next.Microphone is { Armed:true, PreparedMs: <= 2000, PrepareRetryMs:0 }
                && Environment.TickCount64 >= nextPrepare)
            {
                nextPrepare = Environment.TickCount64 + 4000;
                var prepared = await Task.Run(() => client(new {op="micPrepare", setup}));
                if (Accept(version)) ShowState(prepared);
            }
        }
        catch (Exception ex) { if (Accept(version)) Explain(ex); }
        finally { sampling = false; Schedule(); }
    }

    private async Task Perform(Func<Func<object,Snapshot>,Task> work)
    {
        if (native is not { } client || working || paused || closed || checking) return;
        EndEdit();
        working = true;
        ++epoch;
        UpdateControls();
        try { await work(client); }
        catch (Exception ex) { if (!closed) Explain(ex); }
        finally
        {
            // A snapshot sampled while the command was running can arrive after its result.
            ++epoch;
            working = false;
            UpdateControls();
            Schedule();
        }
    }

    private void Explain(Exception ex)
    {
        Feedback.Text = ex switch
        {
            DeviceError error => error.Message,
            OperationCanceledException => "操作已取消，已保存的同步副本保留。",
            _ when Delivery.FileError(ex) => "文件或目录不可用，请检查磁盘、路径和权限。",
            _ => "无法完成操作，请刷新设备状态或检查应用和运行时版本。"
        };
    }

    private bool Save(Preferences next)
    {
        try { next.Save(); prefs = next; return true; }
        catch (Exception ex) when (Delivery.FileError(ex))
        { Feedback.Text = "无法保存本机设置，已保留原配置。"; return false; }
        finally { UpdateControls(); }
    }

    private void ClearList()
    {
        last = null;
        revision = null;
        Filter();
    }

    private void ShowState(Snapshot next)
    {
        bool change = Setup != next.Pairing.Setup;
        bool maintained = state?.Usb.Active == true && !next.Usb.Active;
        state = next;
        if (change)
        {
            ClearList();
            pending.Clear();
            delivery?.Cancel();
            refresh.Clear();
            LibraryHint.Text = "按住 Ctrl 或 Shift 可多选。同步会保留 E1 原件。";
        }
        if (maintained && Setup != null && next.Usb.State is "complete" or "ready")
            refresh.Request(Setup, ArchiveFolder?.Identity);
        var mic = next.Microphone;
        if (mic.Armed && (mic.PrepareRetryMs > 0 || mic.PreparedMs > 2000))
            nextPrepare = Environment.TickCount64 + Standby.Delay(mic.PreparedMs,mic.PrepareRetryMs);
        else if (!mic.Armed) nextPrepare = 0;
        if (next.Archive.Active)
        {
            var job = next.Archive;
            string progress = job.Total == 0 ? "" : $"    {DeviceList.Size(job.Copied)} / {DeviceList.Size(job.Total)}";
            LibraryHint.Text = $"已同步 {job.CompletedCount} 条，共 {job.TotalCount} 条{progress}";
        }
        UpdateControls();
    }

    private void UpdateControls()
    {
        if (DeviceTitle == null || Run == null) return;
        bool ready = native != null && !paused && !closed;
        bool available = ready && !Busy;
        bool paired = Setup != null;
        var usb = state?.Usb;
        var keys = state?.Keys;
        var mic = state?.Microphone;
        var list = last?.Recordings;
        bool activeKeys = keys?.Active == true;
        bool recording = mic?.Active == true;
        bool armed = mic?.Armed == true;
        bool exclusive = available && !activeKeys && !armed;
        if (native != null)
            RuntimeLabel.Text = paused ? "已暂停" : recording ? "正在传音" :
                usb?.Active == true ? "USB 维护中" : syncing ? "正在同步" :
                Connected ? "Wi-Fi 已连接" : paired ? "已配对 · 未连接" : "等待配对";
        DeviceTitle.Text = Connected ? "我的 E1" : paired ? "连接 E1" : "设置 E1";
        ConnectionText.Text = last?.Message ?? state?.Pairing.Message ?? "请连接 E1 或检查本机运行时。";
        BatteryValue.Text = list?.BatteryText ?? "—";
        SpaceValue.Text = list?.SpaceText ?? "—";
        RecordingCount.Text = list == null ? "—" : $"{list.Count} 条";
        var info = RuntimeLabel.Text;
        if (list?.Battery is >= 0 and <= 100) info += $" · 电量 {list.BatteryText}";
        if (list?.AvailableBytes != null) info += $" · 剩余 {list.SpaceText}";
        TrayInfo?.Invoke(info);
        RefreshDevice.IsEnabled = RefreshLibrary.IsEnabled = available && paired;
        AutoClock.IsEnabled = available && paired;
        AutoClock.IsChecked = paired && prefs.ClockSetup == Setup;
        UndoClock.IsEnabled = available && Connected && list?.ClockUndo != null;
        ClockHint.Text = last?.ClockMessage ?? ClockHelp;
        ClockHint.Foreground = last?.ClockOutOfRange == true ? Brushes.SaddleBrown : Brushes.DarkSlateGray;
        InspectUsb.IsEnabled = exclusive;
        ImportPair.IsEnabled = exclusive && !paired;
        UsbHint.Text = usb switch
        {
            null => "",
            {State:"idle"} => "检查计划可能请求 USB 调试授权。安装前仍需你确认。",
            _ => usb.Message
        };
        var ticket = usb?.Plan != null ? usb.ConfirmationId : null;
        if (ticket != planTicket)
        {
            planTicket = ticket;
            UsbActions.ItemsSource = ticket == null ? null : usb!.AllowedActions
                .Select(name => new UsbOption(name, Operation(name))).Where(option => option.Title != "").ToArray();
            UsbActions.SelectedIndex = -1;
        }
        UsbOptions.Visibility = UsbActions.Items.Count != 0 ? Visibility.Visible : Visibility.Collapsed;
        UsbActions.IsEnabled = exclusive && ticket != null;
        ApplyUsb.IsEnabled = UsbActions.IsEnabled && UsbActions.SelectedValue is string;
        ChooseArchive.IsEnabled = available && paired;
        ChooseDrop.IsEnabled = available && ArchiveFolder != null;
        ArchivePath.Text = ArchiveFolder == null ? "选择本机或可移动磁盘上的同步目录" : $"同步到  {ArchiveFolder.Directory}";
        ArchivePath.ToolTip = ArchiveFolder?.Directory;
        DropPath.Text = DropFolder == null ? "同步后投递已关闭" : $"投递到  {DropFolder.Directory}";
        DropPath.ToolTip = DropFolder?.Directory;
        ChooseDrop.Content = DropFolder == null ? "启用同步后投递…" : "更改投递目录…";
        StopDrop.Visibility = DropFolder == null ? Visibility.Collapsed : Visibility.Visible;
        StopDrop.IsEnabled = available;
        RetryDrop.Visibility = pending.Count != 0 && DropFolder != null ? Visibility.Visible : Visibility.Collapsed;
        RetryDrop.IsEnabled = available;
        CancelSync.Visibility = (syncing && state?.Archive.Active == true) || delivery != null
            ? Visibility.Visible : Visibility.Collapsed;
        CancelSync.IsEnabled = delivery != null || !cancelRequested;
        CancelSync.Content = delivery != null ? "取消投递" : "取消同步";
        UpdateSelection();
        ArmVoice.IsEnabled = ready && !working && !checking && (armed || (Connected && !Busy && !activeKeys));
        ArmVoice.Content = armed ? "关闭待命" : "开启待命";
        SendVoice.IsEnabled = ready && (recording || (armed && !working && !checking && Connected));
        SendVoice.Content = recording ? "停止传音" : "开始传音";
        VoiceHint.Text = !armed && !recording ? "待命已关闭，不会采音。" :
            mic!.PrepareRetryMs > 0 && !recording ? "预连接暂不可用，将稍后重试。" :
            mic.PreparedMs > 0 && !recording ? "已待命，尚未采音。" : mic.Message;
        KeyEditor.IsEnabled = ready && !activeKeys && !working && !checking;
        ResetKeys.IsEnabled = KeyEditor.IsEnabled && !prefs.Profile.IsDefault;
        ToggleKeys.IsEnabled = ready && (activeKeys || (available && Connected && editing == null));
        ToggleKeys.Content = activeKeys ? "关闭按键接管" : "开启按键接管";
        if (editing == null) KeysHint.Text = keys?.Message ?? "请先设置要发送的快捷键。";
        ShowBindings();
        SetBusy(native != null && !exclusive);
    }

    private static string Operation(string? op) => op switch {
        "install" => "安装加密设备服务", "update-agent" => "更新设备服务",
        "disable" => "停用设备服务", "cleanup-tls" => "移除本机安装的服务",
        "recover-agent" => "恢复设备更新", "resume" => "恢复或启用服务", _ => ""
    };

    private void OnUsbSelection(object sender, SelectionChangedEventArgs e) =>
        ApplyUsb.IsEnabled = UsbActions.IsEnabled && UsbActions.SelectedValue is string;

    private async Task ReadList(Func<object,Snapshot> client, ulong? undo = null)
    {
        if (Setup is not { } setup) return;
        refresh.Clear();
        int version = epoch;
        var request = prefs.Refresh(setup, undo);
        Feedback.Text = "正在验证设备身份并读取录音列表…";
        try
        {
            var next = await Task.Run(() => client(request));
            if (!Accept(version)) return;
            ShowState(next);
            if (setup != Setup) return;
            last = next.Connection;
            revision = next.Revision;
            Filter();
            Feedback.Text = last?.ClockOutOfRange == true ? last.ClockMessage :
                Connected ? "设备状态与录音列表已更新。" : last?.Message ?? "未能读取设备状态。";
        }
        catch
        {
            if (Accept(version)) ClearList();
            throw;
        }
    }

    private async void OnRefresh(object sender,RoutedEventArgs e) => await OpenWorkspace();

    private async void OnAutoClock(object sender, RoutedEventArgs e)
    {
        if (Setup is not { } setup || Busy) { UpdateControls(); return; }
        bool enabled = AutoClock.IsChecked == true;
        if (enabled && !Confirm("开启自动校时", ClockHelp + "仅对当前加密配对生效，启用后立即检查。"))
        { UpdateControls(); return; }
        if (!Save(prefs with { ClockSetup = enabled ? setup : null })) return;
        if (enabled) await Perform(client => ReadList(client));
        else { if (last != null) last = last with { ClockMessage=null, ClockOutOfRange=false };
            Feedback.Text = "已关闭自动校时。"; UpdateControls(); }
    }

    private async void OnUndoClock(object sender, RoutedEventArgs e)
    {
        if (Busy || !Connected || last?.Recordings?.ClockUndo is not { } receipt ||
            !Confirm("撤销校时","将关闭自动校时，并请求 E1 还原上次校时前的时间偏差。")) return;
        if (Save(prefs with { ClockSetup=null })) await Perform(client => ReadList(client,receipt));
    }

    private bool Confirm(string title,string text) =>
        MessageBox.Show(this,text,title,MessageBoxButton.OKCancel,MessageBoxImage.Information,
            MessageBoxResult.Cancel) == MessageBoxResult.OK;

    private async void OnInspect(object sender,RoutedEventArgs e) =>
        await Maintenance(new { op="usbCheck" });

    private async Task Maintenance(object request)
    {
        await Perform(async client => {
            inspecting = true;
            try
            {
                var next = await Task.Run(() => client(request));
                ClearList();
                ShowState(next);
                if (next.Usb.State is "complete" or "ready" && Setup != null)
                    refresh.Request(Setup, ArchiveFolder?.Identity);
                Feedback.Text = next.Usb.Message;
            }
            finally { inspecting = false; }
        });
    }

    private async void OnApply(object sender,RoutedEventArgs e)
    {
        var usb = state?.Usb;
        if (UsbActions.SelectedValue is not string operation || usb == null || !usb.AllowedActions.Contains(operation) ||
            usb.ConfirmationId is not { } confirmation || confirmation != planTicket || usb.Plan is not { } plan) return;
        var title = Operation(operation);
        var effect = operation switch {
            "disable" => "将停止设备服务。安装和配对保留，重新启用需连接 USB。",
            "cleanup-tls" => "将移除本机安装的服务、启动入口和对应恢复材料。保留原厂程序、录音和 ADB 授权。重新连接需重新安装。",
            _ => "仅变更核对过的自有服务文件。操作中请保持 USB 连接。"
        };
        var detail = $"设备目录  {plan.DirectoryPattern}\n启动入口  {plan.Hook}\n设备程序 SHA-256  {plan.HelperSha256}" +
            $"\n\n涉及的文件\n{string.Join("\n",plan.ManagedFiles)}\n\n{plan.Recovery}";
        if (title != "" && ConfirmUsb(title, effect, detail) && confirmation == planTicket &&
            UsbActions.SelectedValue as string == operation && ApplyUsb.IsEnabled)
            await Maintenance(new {op="usbApply",operation,confirmation,confirmed=true});
    }

    private bool ConfirmUsb(string title, string effect, string detail)
    {
        var dialog = new Window { Title = title, Owner = this, Width = 560, Height = 490,
            MinWidth = 400, MinHeight = 310, WindowStartupLocation = WindowStartupLocation.CenterOwner };
        var panel = new DockPanel { Margin = new Thickness(18) };
        var note = new TextBlock { Text = effect, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0,0,0,12) };
        DockPanel.SetDock(note,Dock.Top);
        panel.Children.Add(note);
        var buttons = new StackPanel { Orientation=Orientation.Horizontal, HorizontalAlignment=HorizontalAlignment.Right,
            Margin=new Thickness(0,14,0,0) };
        DockPanel.SetDock(buttons,Dock.Bottom);
        var cancel = new Button { Content="取消", IsCancel=true, IsDefault=true, Padding=new Thickness(14,6,14,6) };
        var apply = new Button { Content=title, Margin=new Thickness(10,0,0,0), Padding=cancel.Padding };
        apply.Click += (_,_) => dialog.DialogResult = true;
        buttons.Children.Add(cancel);
        buttons.Children.Add(apply);
        panel.Children.Add(buttons);
        panel.Children.Add(new TextBox { Text=detail, IsReadOnly=true, TextWrapping=TextWrapping.Wrap,
            VerticalScrollBarVisibility=ScrollBarVisibility.Auto, Padding=new Thickness(10) });
        dialog.Content = panel;
        return dialog.ShowDialog() == true;
    }

    private async void OnImportPair(object sender,RoutedEventArgs e)
    {
        var picker = new OpenFileDialog { Filter="E1 加密连接配对|*.json", Title="选择原维护电脑上的 wifi-session.json", CheckFileExists=true };
        if (picker.ShowDialog(this) != true) return;
        await Perform(async client => {
            var path = picker.FileName;
            int version = epoch;
            var preview = await Task.Run(() => {
                using var hold = Folder.HoldParent(path);
                return client(new {op="previewPairing",path}).Preview ?? throw new InvalidDataException();
            });
            if (!Accept(version) || !Confirm("核对设备指纹", $"请核对文件来自你信任的原维护电脑。\n\n设备指纹\n{preview.Fingerprint}\n\n" +
                "验证成功后仅保存连接凭据，维护权保留在原电脑。请妥善保管配对文件，不要发给他人。") || !Accept(version)) return;
            Feedback.Text = "正在验证配对与设备身份…";
            var next = await Task.Run(() => {
                using var hold = Folder.HoldParent(path);
                return client(new {op="importPairing",path,ticket=preview.Ticket,confirmed=true});
            });
            if (!Accept(version)) return;
            ShowState(next);
            await ReadList(client);
        });
    }
    private void OnSearch(object sender, TextChangedEventArgs e) => Filter();

    private void Filter()
    {
        if (Recordings == null) return;
        var text = Search.Text.Trim();
        var rows = last?.Recordings?.Items ?? [];
        Recordings.ItemsSource = text.Length == 0 ? rows : rows.Where(r =>
            r.Filename.Contains(text,StringComparison.CurrentCultureIgnoreCase) || r.Created.Contains(text)).ToArray();
        LibraryEmpty.Text = !Connected ? "请先连接 E1 并刷新录音列表。" :
            text.Length != 0 ? "没有匹配的录音。" : "当前设备没有录音。";
        LibraryEmpty.Visibility = Recordings.Items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        UpdateSelection();
    }

    private void OnSelectionChanged(object sender, SelectionChangedEventArgs e) => UpdateSelection();
    private void UpdateSelection()
    {
        if (SyncSelected == null) return;
        int count = Recordings.SelectedItems.Count;
        SyncSelected.Content = count == 0 ? "同步所选" : $"同步所选（{count}）";
        SyncSelected.IsEnabled = !Busy && Connected && ArchiveFolder != null && count is > 0 and <= 1000 &&
            Recordings.SelectedItems.Cast<Recording>().All(r => r.Available);
    }

    private Folder? PickFolder(string title)
    {
        var picker = new OpenFolderDialog { Title=title };
        if (picker.ShowDialog(this) != true) return null;
        try { return Folder.Select(picker.FolderName); }
        catch (Exception ex) when (Delivery.FileError(ex))
        {
            Feedback.Text = "请选择本机磁盘上的实际文件夹。网络驱动器、链接和不可用目录不能用于同步。";
            return null;
        }
    }

    private void OnChooseArchive(object sender, RoutedEventArgs e)
    {
        if (Setup is not { } setup || Busy || PickFolder("选择录音同步目录") is not { } folder ||
            setup != Setup || Busy || folder == ArchiveFolder) return;
        if (DropFolder != null && !Confirm("更改同步目录","更改后将关闭原投递设置并清空本次重试列表，已保存的录音不会删除。")) return;
        if (!Save(prefs with { ArchiveSetup=setup, Archive=folder, Drop=null })) return;
        refresh.Clear();
        pending.Clear();
        LibraryHint.Text = "已选择同步目录。请选择录音后点击「同步所选」。";
        UpdateControls();
    }

    private void OnChooseDrop(object sender, RoutedEventArgs e)
    {
        if (ArchiveFolder is not { } archive || Busy || PickFolder("选择另一处本机投递目录") is not { } folder ||
            archive != ArchiveFolder || Busy) return;
        if (archive.Identity == folder.Identity) { Feedback.Text="投递目录不能与同步目录相同。"; return; }
        if (!Confirm("启用同步后投递", $"此后新同步且校验通过的录音会额外复制到以下文件夹。\n\n{folder.Directory}\n\n不会覆盖同名文件。请确认该目录的访问权限和云同步设置。")) return;
        if (Save(prefs with { Drop=folder })) LibraryHint.Text = pending.Count == 0
            ? "已启用投递，仅复制此后新同步的录音。" : "可点击「重试投递」将本次未成功的录音复制到新目录。";
    }

    private void OnStopDrop(object sender,RoutedEventArgs e)
    {
        if (Busy || !Save(prefs with { Drop=null })) return;
        pending.Clear();
        LibraryHint.Text = "已关闭同步后投递，已有文件保留。";
        UpdateControls();
    }

    private async void OnSync(object sender,RoutedEventArgs e)
    {
        if (!SyncSelected.IsEnabled || Setup is not { } setup || ArchiveFolder is not { } archive ||
            revision is not { } listed) return;
        var ids = Recordings.SelectedItems.Cast<Recording>().Select(r => r.Id).ToArray();
        await Perform(async client => {
            syncing = true;
            cancelRequested = false;
            LibraryHint.Text = "正在重新核对所选录音…";
            UpdateControls();
            Schedule();
            Snapshot next;
            try
            {
                next = await Task.Run(() => {
                    using var hold = archive.Hold();
                    return client(new {op="sync", setup, revision=listed, directory=hold.AccessPath, ids});
                });
            }
            finally { syncing = false; }
            if (closed) return;
            ShowState(next);
            LibraryHint.Text = next.Archive.Message;
            if (setup != Setup || archive != ArchiveFolder || DropFolder is not { } target) return;
            var fresh = next.Archive.ForDelivery(cancelRequested);
            if (cancelRequested && next.Archive.State == "complete")
                LibraryHint.Text = "同步已完成，已按请求跳过投递。";
            if (fresh.Length > 0) await Deliver(client,setup,archive,target,fresh);
        });
    }

    private async void OnCancel(object sender,RoutedEventArgs e)
    {
        if (delivery != null) delivery.Cancel();
        else if (syncing && state?.Archive is {Active:true} job && native is { } client)
        {
            cancelRequested = true;
            CancelSync.IsEnabled = false;
            try { await Task.Run(() => client(new {op="cancelSync",runId=job.RunId})); }
            catch (Exception ex) { Explain(ex); }
        }
    }

    private async void OnRetryDrop(object sender,RoutedEventArgs e)
    {
        if (Busy || Setup is not { } setup || ArchiveFolder is not { } archive || DropFolder is not { } target) return;
        await Perform(client => Deliver(client,setup,archive,target,pending.ToArray()));
    }

    private async Task Deliver(Func<object,Snapshot> client,string setup,Folder archive,Folder target,SyncedFile[] files)
    {
        using var cancellation = new CancellationTokenSource();
        delivery = cancellation;
        var token = cancellation.Token;
        var original = LibraryHint.Text;
        LibraryHint.Text = "正在校验并投递录音…";
        UpdateControls();
        try
        {
            var result = await Task.Run(() => {
                if (client(new {op="snapshot"}).Pairing.Setup != setup) throw new OperationCanceledException();
                return Delivery.Copy(archive,target,files,token);
            });
            if (Setup != setup || ArchiveFolder != archive) return;
            RememberPending(files,result.Pending);
            var summary = pending.Count == 0
                ? $"已投递 {result.Copied} 条，内容相同的副本已跳过。"
                : $"已保留同步副本，{pending.Count} 条待重试。{result.Reason}";
            LibraryHint.Text = state?.Archive.State is "failed" or "cancelled" ? original + " " + summary : summary;
        }
        catch (Exception ex)
        {
            if (Setup == setup && ArchiveFolder == archive) RememberPending(files,files);
            LibraryHint.Text = "投递未完成，已保留同步副本。可点击「重试投递」。";
            Explain(ex);
        }
        finally { delivery = null; }
    }

    private void RememberPending(SyncedFile[] attempted,SyncedFile[] failed)
    {
        var names = attempted.Select(f => f.Path).ToHashSet(StringComparer.OrdinalIgnoreCase);
        pending.RemoveAll(f => names.Contains(f.Path));
        pending.AddRange(failed.DistinctBy(f => f.Path,StringComparer.OrdinalIgnoreCase));
    }

    private async Task Interrupt(string op)
    {
        if (native is not { } client) return;
        try
        {
            await Task.Run(() => client(new {op}));
            Notify();
        }
        catch (Exception ex) { Explain(ex); }
    }

    private Task InputCommand(object command) => Perform(async client => {
        int version = epoch;
        var next = await Task.Run(() => client(command));
        if (Accept(version)) ShowState(next);
    });

    private async void OnArm(object sender,RoutedEventArgs e)
    {
        if (state?.Microphone.Armed == true) { await Interrupt("micIdle"); return; }
        if (Setup is not { } setup || !Connected) return;
        nextPrepare = Environment.TickCount64 + 4000;
        await InputCommand(new {op="micArm",setup,confirmed=true});
    }

    private async void OnSendVoice(object sender,RoutedEventArgs e)
    {
        if (state?.Microphone.Active == true) { await Interrupt("micStop"); return; }
        if (Setup is not { } setup || !Connected || state?.Microphone.Armed != true) return;
        await InputCommand(new {op="micStart",setup,confirmed=true});
    }

    private async void OnToggleKeys(object sender, RoutedEventArgs e)
    {
        if (state?.Keys.Active == true) { await Interrupt("keysOff"); return; }
        if (Setup is not { } setup || !Connected || !Confirm("接管 E1 实体按键",
            "接管后，除锁屏键外的原机按键功能将暂停。已设置的快捷键会发送到当前前台应用。未设置的音量键不会调节原机音量。\n\n此操作不会开启麦克风。")) return;
        if (setup == Setup && Connected)
            await InputCommand(new {op="keysOn",setup,profile=prefs.Profile,confirmed=true});
    }

    private Button? editing;
    private readonly List<int> modifiers = [];
    private void ShowBindings()
    {
        foreach (var button in new[] { RecordKey, StopKey, MarkKey, VolumeUp, VolumeDown })
            button.Content = button == editing ? "请按下快捷键…" : prefs.Profile.At(Code(button))?.ToString() ?? "未设置";
        ClearUp.IsEnabled = prefs.Profile.VolumeUp != null;
        ClearDown.IsEnabled = prefs.Profile.VolumeDown != null;
    }
    private static int Code(Button button) => int.Parse((string)button.Tag);
    private void EndEdit()
    {
        if (editing == null) return;
        editing.LostKeyboardFocus -= EditLostFocus;
        editing = null;
        modifiers.Clear();
        UpdateControls();
    }
    private void EditLostFocus(object sender,KeyboardFocusChangedEventArgs e) => EndEdit();
    private void OnEditKey(object sender,RoutedEventArgs e)
    {
        EndEdit();
        editing = (Button)sender;
        editing.Focus();
        editing.LostKeyboardFocus += EditLostFocus;
        KeysHint.Text = "按下新快捷键，可用回车、修饰键、F1 至 F12 或组合键。";
        UpdateControls();
    }
    private void OnClearKey(object sender,RoutedEventArgs e) => Assign((Button)sender,null);
    private void OnResetKeys(object sender, RoutedEventArgs e)
    {
        EndEdit();
        if (ResetKeys.IsEnabled && Confirm("恢复默认快捷键",
            "录音与暂停将恢复为 F9，STOP 恢复为回车，MARK 恢复为 F10。音量加和音量减将清除映射。")
            && ResetKeys.IsEnabled && Save(prefs with {Profile=new Bindings()}))
            Feedback.Text = "已恢复默认快捷键。";
    }
    private void Assign(Button button,Chord? chord)
    {
        EndEdit();
        if (!prefs.Profile.TryAssign(Code(button),chord,out var profile))
        {
            Feedback.Text = "该组合不可用或与其他按键冲突，请用修饰键搭配字母、数字或空格。";
            return;
        }
        if (Save(prefs with {Profile=profile})) Feedback.Text = "已保存快捷键。接管开启后才会发送。";
    }

    private void EditKeyDown(object sender,KeyEventArgs e)
    {
        if (editing is not { } button || !button.IsKeyboardFocused) return;
        e.Handled = true;
        if (e.IsRepeat) return;
        var key = e.Key == Key.System ? e.SystemKey : e.Key;
        if (key == Key.Escape) { EndEdit(); return; }
        var vk = KeyInterop.VirtualKeyFromKey(key);
        if (Chord.Modifier(vk)) { if (!modifiers.Contains(vk)) modifiers.Add(vk); return; }
        Assign(button,new Chord(vk,modifiers.ToArray()));
    }

    private void EditKeyUp(object sender,KeyEventArgs e)
    {
        if (editing is not { } button || !button.IsKeyboardFocused) return;
        e.Handled = true;
        var vk = KeyInterop.VirtualKeyFromKey(e.Key == Key.System ? e.SystemKey : e.Key);
        if (!modifiers.Contains(vk)) return;
        if (modifiers.Count == 1) Assign(button,new Chord(vk,[]));
        else EndEdit();
    }
}
