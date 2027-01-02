package io.github.stwbzy.snailxr;

import android.Manifest;
import android.app.NativeActivity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.os.LocaleList;
import android.system.ErrnoException;
import android.system.Os;
import android.util.Log;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;

/** NativeActivity host plus low-latency Wi-Fi lock and bounded M8 runtime capability inventory. */
public final class SnailActivity extends NativeActivity {
    private static final String TAG = "SnailXR";
    private static final String AVC_MIME = MediaFormat.MIMETYPE_VIDEO_AVC;
    private static final int REPORT_LIMIT = 32;
    private static final int REQUEST_STARTUP_PERMISSIONS = 1001;
    /** Runtime hand-tracking permission declared only on Android XR builds. */
    private static final String ANDROID_XR_HAND_TRACKING = "android.permission.HAND_TRACKING";
    private static final int REQUEST_BODY_TRACKING = 1002;
    /** Older and newer names of the Meta body tracking permission. */
    private static final String[] BODY_TRACKING_PERMISSIONS = {
        "com.oculus.permission.BODY_TRACKING",
        "horizonos.permission.BODY_TRACKING",
    };
    private static final int REQUEST_SCENE = 1003;
    /** Older and newer names of the permission to measure the room. */
    private static final String[] SCENE_PERMISSIONS = {
        "com.oculus.permission.USE_SCENE",
        "horizonos.permission.USE_SCENE",
    };
    private static final String LAB_STOP_EXTRA = "snailxr_lab_stop";
    /** Sent by the system; the constant is hidden in AudioManager. */
    private static final String VOLUME_CHANGED = "android.media.VOLUME_CHANGED_ACTION";
    private WifiManager.WifiLock wifiLock;
    private final AtomicBoolean volumeChanged = new AtomicBoolean();
    private final BroadcastReceiver volumeReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            volumeChanged.set(true);
        }
    };
    private boolean volumeReceiverRegistered;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        exportSystemLocale();
        super.onCreate(savedInstanceState);
        if (!finishDebugLabRun(getIntent())) {
            acquireLowLatencyWifiLock();
            listenToVolume();
            ensureStartupPermissions();
            reportAvcDecoder();
        }
    }

    /** Export the languages of the headset, best first, before NativeActivity spawns android_main. */
    private static void exportSystemLocale() {
        try {
            // With their region: "zh-Hant-TW,en-US" says which Chinese.
            String languages = LocaleList.getDefault().toLanguageTags();
            if (!languages.isEmpty()) {
                Os.setenv("SNAILXR_LOCALE", languages, true);
            }
        } catch (ErrnoException | RuntimeException error) {
            Log.w(TAG, "Unable to export system locale: " + error.getMessage());
        }
    }

    /** The volume buttons bring the hands back in sleep mode. */
    private void listenToVolume() {
        try {
            IntentFilter filter = new IntentFilter(VOLUME_CHANGED);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(volumeReceiver, filter, Context.RECEIVER_EXPORTED);
            } else {
                registerReceiver(volumeReceiver, filter);
            }
            volumeReceiverRegistered = true;
        } catch (RuntimeException error) {
            Log.w(TAG, "Unable to listen to the volume: " + error.getMessage());
        }
    }

    /** Called from native code (any thread): the volume changed since the last call. */
    public boolean takeVolumeChanged() {
        return volumeChanged.getAndSet(false);
    }
    private void ensureStartupPermissions() {
        try {
            List<String> needed = new ArrayList<>();
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                    != PackageManager.PERMISSION_GRANTED) {
                needed.add(Manifest.permission.RECORD_AUDIO);
            }
            if (manifestDeclaresPermission(ANDROID_XR_HAND_TRACKING)
                    && getPackageManager().hasSystemFeature("android.software.xr.api.openxr")
                    && checkSelfPermission(ANDROID_XR_HAND_TRACKING)
                    != PackageManager.PERMISSION_GRANTED) {
                needed.add(ANDROID_XR_HAND_TRACKING);
            }
            if (!needed.isEmpty()) {
                requestPermissions(
                        needed.toArray(new String[0]),
                        REQUEST_STARTUP_PERMISSIONS);
            }
        } catch (RuntimeException error) {
            Log.w(TAG, "Unable to request startup permissions: " + error.getMessage());
        }
    }

    private boolean manifestDeclaresPermission(String permission) {
        try {
            PackageInfo info = getPackageManager()
                    .getPackageInfo(getPackageName(), PackageManager.GET_PERMISSIONS);
            if (info == null || info.requestedPermissions == null) {
                return false;
            }
            for (String declared : info.requestedPermissions) {
                if (permission.equals(declared)) {
                    return true;
                }
            }
        } catch (PackageManager.NameNotFoundException | RuntimeException error) {
            Log.w(TAG, "Unable to inspect declared permissions: " + error.getMessage());
        }
        return false;
    }

    /** Called from native code (any thread): Meta body tracking may run. */
    public boolean bodyTrackingPermissionGranted() {
        return anyGranted(BODY_TRACKING_PERMISSIONS);
    }

    /** Called from native code (any thread): the room may be measured. */
    public boolean scenePermissionGranted() {
        return anyGranted(SCENE_PERMISSIONS);
    }

    private boolean anyGranted(String[] names) {
        for (String permission : names) {
            try {
                if (checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) {
                    return true;
                }
            } catch (RuntimeException error) {
                Log.w(TAG, "Unable to check " + permission + ": " + error.getMessage());
            }
        }
        return false;
    }

    /**
     * Called from native code (any thread) the first time the PC chooses
     * Meta body tracking. Returns whether the prompt was scheduled.
     */
    public boolean requestBodyTrackingPermission() {
        return requestOnUiThread(BODY_TRACKING_PERMISSIONS, REQUEST_BODY_TRACKING);
    }

    /**
     * Called from native code (any thread) the first time the wireframe room is
     * switched on. Returns whether the prompt was scheduled.
     */
    public boolean requestScenePermission() {
        return requestOnUiThread(SCENE_PERMISSIONS, REQUEST_SCENE);
    }

    private boolean requestOnUiThread(String[] names, int request) {
        try {
            runOnUiThread(() -> {
                try {
                    requestPermissions(names, request);
                } catch (RuntimeException error) {
                    Log.w(TAG, "Unable to request " + names[0] + ": " + error.getMessage());
                }
            });
            return true;
        } catch (RuntimeException error) {
            Log.w(TAG, "Unable to schedule a permission request: " + error.getMessage());
            return false;
        }
    }

    @Override
    public void onRequestPermissionsResult(
            int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == REQUEST_STARTUP_PERMISSIONS) {
            if (permissions != null && grantResults != null) {
                for (int i = 0; i < Math.min(permissions.length, grantResults.length); i++) {
                    boolean granted = grantResults[i] == PackageManager.PERMISSION_GRANTED;
                    Log.i(TAG, permissions[i] + " permission result: granted=" + granted);
                }
            }
        } else if (requestCode == REQUEST_BODY_TRACKING) {
            Log.i(TAG, "BODY_TRACKING permission result: granted="
                    + bodyTrackingPermissionGranted());
        } else if (requestCode == REQUEST_SCENE) {
            Log.i(TAG, "USE_SCENE permission result: granted=" + scenePermissionGranted());
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (!isFinishing()) {
            acquireLowLatencyWifiLock();
        }
    }

    @Override
    protected void onPause() {
        releaseLowLatencyWifiLock();
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        if (volumeReceiverRegistered) {
            volumeReceiverRegistered = false;
            unregisterReceiver(volumeReceiver);
        }
        releaseLowLatencyWifiLock();
        super.onDestroy();
    }

    private void acquireLowLatencyWifiLock() {
        try {
            if (wifiLock == null) {
                WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                if (wm == null) {
                    return;
                }
                int mode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                        ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                        : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
                wifiLock = wm.createWifiLock(mode, "SnailXR:LowLatency");
                wifiLock.setReferenceCounted(false);
            }
            if (!wifiLock.isHeld()) {
                wifiLock.acquire();
                Log.i(TAG, "Acquired low-latency Wi-Fi lock");
            }
        } catch (RuntimeException error) {
            Log.w(TAG, "Unable to acquire low-latency Wi-Fi lock: " + error.getMessage());
        }
    }

    private void releaseLowLatencyWifiLock() {
        try {
            if (wifiLock != null && wifiLock.isHeld()) {
                wifiLock.release();
                Log.i(TAG, "Released low-latency Wi-Fi lock");
            }
        } catch (RuntimeException error) {
            Log.w(TAG, "Unable to release low-latency Wi-Fi lock: " + error.getMessage());
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        finishDebugLabRun(intent);
    }

    /** Exercise NativeActivity destruction, not process kill. Debug APKs only. */
    private boolean finishDebugLabRun(Intent intent) {
        boolean debuggable = (getApplicationInfo().flags & ApplicationInfo.FLAG_DEBUGGABLE) != 0;
        if (debuggable && intent != null && intent.getBooleanExtra(LAB_STOP_EXTRA, false)) {
            Log.i(TAG, "CAL5 debug lab finish requested; native owner must emit cleanup report");
            finish();
            return true;
        }
        return false;
    }

    private static void reportAvcDecoder() {
        MediaCodecInfo selected = null;
        for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.ALL_CODECS).getCodecInfos()) {
            if (info.isEncoder() || !supportsType(info, AVC_MIME)) {
                continue;
            }
            if (selected == null || "c2.qti.avc.decoder".equals(info.getName())) {
                selected = info;
            }
            if ("c2.qti.avc.decoder".equals(info.getName())) {
                break;
            }
        }
        if (selected == null) {
            Log.e(TAG, "M8 AVC runtime capabilities failed: no decoder");
            return;
        }

        try {
            MediaCodecInfo.CodecCapabilities caps = selected.getCapabilitiesForType(AVC_MIME);
            MediaCodecInfo.VideoCapabilities video = caps.getVideoCapabilities();
            boolean baselineLevel3 = false;
            int profileCount = Math.min(caps.profileLevels.length, REPORT_LIMIT);
            int[] profiles = new int[profileCount * 2];
            for (int index = 0; index < profileCount; index++) {
                MediaCodecInfo.CodecProfileLevel item = caps.profileLevels[index];
                profiles[index * 2] = item.profile;
                profiles[index * 2 + 1] = item.level;
                baselineLevel3 |= item.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline
                        && item.level >= MediaCodecInfo.CodecProfileLevel.AVCLevel3;
            }
            int[] colors = Arrays.copyOf(caps.colorFormats,
                    Math.min(caps.colorFormats.length, REPORT_LIMIT));
            MediaFormat fixture = MediaFormat.createVideoFormat(AVC_MIME, 320, 180);
            fixture.setInteger(MediaFormat.KEY_FRAME_RATE, 30);
            fixture.setInteger(MediaFormat.KEY_PROFILE,
                    MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline);
            fixture.setInteger(MediaFormat.KEY_LEVEL,
                    MediaCodecInfo.CodecProfileLevel.AVCLevel3);
            boolean lowLatency = Build.VERSION.SDK_INT >= 30
                    && caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency);

            Log.i(TAG, "M8 AVC runtime capabilities passed: name=" + selected.getName()
                    + " canonical=" + selected.getCanonicalName()
                    + " hardware=" + selected.isHardwareAccelerated()
                    + " software=" + selected.isSoftwareOnly()
                    + " vendor=" + selected.isVendor()
                    + " max_instances=" + caps.getMaxSupportedInstances()
                    + " low_latency=" + lowLatency
                    + " baseline_level3=" + baselineLevel3
                    + " fixture_supported=" + caps.isFormatSupported(fixture)
                    + " width_range=" + video.getSupportedWidths()
                    + " height_range=" + video.getSupportedHeights()
                    + " width_alignment=" + video.getWidthAlignment()
                    + " height_alignment=" + video.getHeightAlignment()
                    + " bitrate_range=" + video.getBitrateRange()
                    + " frame_rate_range=" + video.getSupportedFrameRates()
                    + " size_rate_320x180_30=" + video.areSizeAndRateSupported(320, 180, 30.0)
                    + " size_rate_1920x1080_72=" + video.areSizeAndRateSupported(1920, 1080, 72.0)
                    + " size_rate_1920x1080_90=" + video.areSizeAndRateSupported(1920, 1080, 90.0)
                    + " size_rate_3664x1920_90=" + video.areSizeAndRateSupported(3664, 1920, 90.0)
                    + " profile_level_pairs=" + Arrays.toString(profiles)
                    + " profile_level_total=" + caps.profileLevels.length
                    + " color_formats=" + Arrays.toString(colors)
                    + " color_format_total=" + caps.colorFormats.length);
        } catch (RuntimeException error) {
            Log.e(TAG, "M8 AVC runtime capabilities failed for " + selected.getName(), error);
        }
    }

    private static boolean supportsType(MediaCodecInfo info, String mime) {
        for (String type : info.getSupportedTypes()) {
            if (mime.equalsIgnoreCase(type)) {
                return true;
            }
        }
        return false;
    }
}
