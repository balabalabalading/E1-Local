using Microsoft.Win32.SafeHandles;
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Threading;

namespace E1Local;

// The drive letter alone does not identify a removable disk. Pin the chain of
// directories against rename/replacement while Rust imports or we deliver.
internal sealed record Folder(string Directory, string Identity)
{
    private const FileAttributes Reject = FileAttributes.ReparsePoint | FileAttributes.Device;
    public static Folder Select(string path)
    {
        using var lease = new Lease(path);
        return lease.Folder;
    }

    public static Lease HoldParent(string path) => new(Path.GetDirectoryName(path) ?? throw new IOException());

    public Lease Hold()
    {
        var lease = new Lease(Directory);
        if (lease.Folder == this) return lease;
        lease.Dispose();
        throw new IOException("磁盘或目录已变化。");
    }

    internal static bool Regular(string path) =>
        (File.GetAttributes(path) & (Reject | FileAttributes.Directory)) == 0;

    internal static string LocalPath(string path)
    {
        if (string.IsNullOrEmpty(path) || !Path.IsPathFullyQualified(path)) throw new IOException();
        if (OperatingSystem.IsWindows())
        {
            if (path.StartsWith(@"\\?\", StringComparison.Ordinal)) path = path[4..];
            if (path.Length < 3 || !char.IsAsciiLetter(path[0]) || path[1] != ':' ||
                path[2] != '\\' || path.AsSpan(2).Contains(':')) throw new IOException();
        }
        return Path.TrimEndingDirectorySeparator(Path.GetFullPath(path));
    }

    internal sealed class Lease : IDisposable
    {
        private readonly List<SafeFileHandle> held = [];
        public Folder Folder { get; }
        public string AccessPath { get; }

        [StructLayout(LayoutKind.Sequential)]
        private struct FileInfoNative
        {
            public uint Attributes;
            public System.Runtime.InteropServices.ComTypes.FILETIME Creation, Access, Write;
            public uint Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        private static extern SafeFileHandle CreateFileW(string path, uint access, uint share,
            IntPtr security, uint creation, uint flags, IntPtr template);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool GetFileInformationByHandle(SafeFileHandle handle, out FileInfoNative info);

        [DllImport("kernel32.dll", CharSet=CharSet.Unicode, ExactSpelling=true, SetLastError=true)]
        private static extern uint GetFinalPathNameByHandleW(SafeFileHandle handle, [Out] char[] result, uint len, uint flags);

        private static string VolumePath(SafeFileHandle directory)
        {
            // VOLUME_NAME_GUID, FILE_NAME_NORMALIZED. Never fall back to a reassigned drive letter.
            char[] buffer = new char[32768];
            uint count = GetFinalPathNameByHandleW(directory,buffer,(uint)buffer.Length,1);
            if (count == 0 || count >= buffer.Length) throw new IOException();
            string path = new(buffer,0,(int)count);
            const string prefix = @"\\?\Volume{";
            if (!path.StartsWith(prefix,StringComparison.OrdinalIgnoreCase) || path.Length < prefix.Length+38 ||
                !Guid.TryParseExact(path.AsSpan(prefix.Length,36),"D",out _) ||
                path.Substring(prefix.Length+36,2) != @"}\") throw new IOException();
            return Path.TrimEndingDirectorySeparator(path);
        }

        public Lease(string path)
        {
            string directory = LocalPath(path);
            var folder = new DirectoryInfo(directory);
            if (!folder.Exists) throw new DirectoryNotFoundException();
            if (!OperatingSystem.IsWindows())
            {
                // The contract tests also run on the Mac development host.
                if ((folder.Attributes & Reject) != 0) throw new IOException();
                AccessPath = directory;
                Folder = new(directory, directory);
                return;
            }
            var drive = new DriveInfo(folder.Root.FullName);
            if (drive.DriveType is not (DriveType.Fixed or DriveType.Removable) || !drive.IsReady)
                throw new IOException();
            var chain = new Stack<DirectoryInfo>();
            for (DirectoryInfo? item = folder; item is not null; item = item.Parent) chain.Push(item);
            try
            {
                FileInfoNative info = default;
                foreach (var item in chain)
                {
                    // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
                    // share read and write, not delete. Never follow a junction.
                    // FILE_LIST_DIRECTORY participates in share checks, unlike metadata-only access.
                    var handle = CreateFileW(item.FullName, 1, 3, IntPtr.Zero, 3, 0x02200000, IntPtr.Zero);
                    held.Add(handle);
                    if (handle.IsInvalid || !GetFileInformationByHandle(handle, out info) ||
                        ((FileAttributes)info.Attributes & (Reject | FileAttributes.Directory)) != FileAttributes.Directory)
                        throw new IOException();
                }
                AccessPath = VolumePath(held[^1]);
                Folder = new(directory, $"{Path.GetPathRoot(AccessPath)}:{info.Volume:x8}:{info.IndexHigh:x8}{info.IndexLow:x8}");
            }
            catch { Dispose(); throw; }
        }
        public void Dispose()
        {
            foreach (var handle in held) handle.Dispose();
            held.Clear();
        }
    }
}

internal sealed record DeliveryResult(int Copied, SyncedFile[] Pending, string? Reason);
internal static class Delivery
{
    public static DeliveryResult Copy(Folder source, Folder target, SyncedFile[] files, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        var selected = files.Where(f => f.Imported).DistinctBy(f => f.Path, StringComparer.OrdinalIgnoreCase).ToArray();
        var pending = new List<SyncedFile>();
        int copied = 0;
        string? error = null;
        try
        {
            using var input = source.Hold();
            using var output = target.Hold();
            if (source.Identity == target.Identity) throw new IOException();
            foreach (var file in selected)
            {
                token.ThrowIfCancellationRequested();
                try { if (Publish(input, output, file, token)) ++copied; }
                catch (Exception ex) when (FileError(ex))
                {
                    pending.Add(file);
                    error ??= ex switch
                    {
                        InvalidDataException => "同步副本已变化，请检查原文件。",
                        Conflict => "投递目录存在不同内容的同名文件，未覆盖。",
                        _ => "请检查文件、目录权限和剩余空间。"
                    };
                }
            }
        }
        catch (Exception ex) when (FileError(ex))
        {
            return new(0, selected, "请确认两个本机目录位于原位置且互不相同。");
        }
        return new(copied,pending.ToArray(),error);
    }

    internal static bool FileError(Exception ex) => ex is IOException or InvalidDataException
        or UnauthorizedAccessException or ArgumentException or NotSupportedException;

    private sealed class Conflict : IOException;

    private static bool Publish(Folder.Lease source, Folder.Lease target, SyncedFile file, CancellationToken token)
    {
        var name = Path.GetFileName(file.Path);
        if (string.IsNullOrEmpty(name) || name is "." or ".." || name.Contains(':'))
            throw new InvalidDataException();
        var path = Path.Combine(source.AccessPath, name);
        if (!string.Equals(path,file.Path,StringComparison.OrdinalIgnoreCase)
            && !string.Equals(Path.Combine(source.Folder.Directory,name),file.Path,StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException();
        var final = Path.Combine(target.AccessPath, name);
        var temp = Path.Combine(target.AccessPath, $".e1-drop-{Guid.NewGuid():N}.tmp");
        bool created = false;
        try
        {
            using (var output = new FileStream(temp,FileMode.CreateNew,FileAccess.Write,FileShare.None))
            {
                created = true;
                if (!Verify(path, file.Sha256, output, token)) throw new InvalidDataException();
                output.Flush(true);
            }
            token.ThrowIfCancellationRequested();
            try
            {
                File.Move(temp,final,overwrite:false);
                created = false;
                return true;
            }
            catch (IOException) when (File.Exists(final))
            {
                if (Verify(final,file.Sha256,null,token)) return false;
                throw new Conflict();
            }
        }
        finally { if (created) File.Delete(temp); }
    }

    private static bool Verify(string path, string expected, Stream? output, CancellationToken token)
    {
        if (!Folder.Regular(path)) return false;
        using var input = new FileStream(path,FileMode.Open,FileAccess.Read,FileShare.Read);
        if (input.Length == 0 || !Folder.Regular(path)) return false;
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        byte[] buffer = new byte[128 * 1024];
        int read;
        while ((read = input.Read(buffer)) > 0)
        {
            token.ThrowIfCancellationRequested();
            hash.AppendData(buffer,0,read);
            output?.Write(buffer,0,read);
        }
        return string.Equals(Convert.ToHexString(hash.GetHashAndReset()),expected,StringComparison.OrdinalIgnoreCase);
    }
}
