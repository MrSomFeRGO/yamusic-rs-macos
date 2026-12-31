package io.github.spolzermod.yamusicrs;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;

/** Плеер в шторке и на экране блокировки. Пока играет музыка, держит процесс на переднем плане. */
public class MediaService extends Service {
    static final int PLAY = 0, PAUSE = 1, NEXT = 2, PREV = 3, LIKE = 4, DISLIKE = 5;

    static native void action(int code);

    static native void seek(long ms);

    static native void volume(int level, int max);

    private static int lastLevel = -1, lastMax;

    // Кнопки меняют громкость STREAM_MUSIC и при погашенном экране.
    public static void readVolume(Context ctx) {
        AudioManager am = ctx.getApplicationContext().getSystemService(AudioManager.class);
        if (am == null) return;
        int max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        int level = am.getStreamVolume(AudioManager.STREAM_MUSIC);
        if (max > 0 && (level != lastLevel || max != lastMax)) {
            lastLevel = level;
            lastMax = max;
            volume(level, max);
        }
    }

    private static final Runnable watchVolume = new Runnable() {
        public void run() {
            readVolume(app);
            main.postDelayed(this, playing ? 400 : 1500);
        }
    };

    private static final String CHANNEL = "playback";
    private static final int ID = 1;
    private static final Handler main = new Handler(Looper.getMainLooper());

    private static Context app;
    private static MediaSession session;
    private static Notification notification;
    private static MediaService running;
    private static boolean playing;
    private static boolean inForeground;
    private static AudioFocusRequest focus;
    private static boolean resumeOnGain;
    private static boolean pendingPlay;
    private static BroadcastReceiver noisy;

    private static final Runnable clearPendingPlay = new Runnable() {
        public void run() {
            pendingPlay = false;
            if (!playing && !resumeOnGain) {
                abandonFocus();
                detachForeground();
            }
        }
    };

    private static void markPendingPlay() {
        pendingPlay = true;
        main.removeCallbacks(clearPendingPlay);
        main.postDelayed(clearPendingPlay, 2000);
    }

    private static void cancelPendingPlay() {
        pendingPlay = false;
        main.removeCallbacks(clearPendingPlay);
    }

    /** Вызывается из Rust с любого потока. */
    public static void update(final Context ctx, final String title, final String artist, final byte[] cover,
            final long duration, final long position, final boolean isPlaying, final boolean liked) {
        main.post(new Runnable() {
            public void run() {
                show(ctx.getApplicationContext(), title, artist, cover, duration, position, isPlaying, liked);
            }
        });
    }

    public static void hide() {
        main.post(new Runnable() {
            public void run() {
                main.removeCallbacks(watchVolume);
                resumeOnGain = false;
                cancelPendingPlay();
                if (running != null) {
                    running.stopForeground(STOP_FOREGROUND_REMOVE);
                    inForeground = false;
                    running.stopSelf();
                }
                if (app != null) {
                    NotificationManager nm = app.getSystemService(NotificationManager.class);
                    if (nm != null) {
                        nm.cancel(ID);
                    }
                }
                if (session != null) {
                    session.release();
                    session = null;
                }
                notification = null;
                playing = false;
                abandonFocus();
                unregisterNoisy();
            }
        });
    }

    private static void show(Context ctx, String title, String artist, byte[] cover, long duration, long position,
            boolean isPlaying, boolean liked) {
        app = ctx;
        if (session == null) {
            session = new MediaSession(ctx, "yamusic-rs");
            main.post(watchVolume);
            session.setCallback(new MediaSession.Callback() {
                public void onPlay() {
                    resumeOnGain = false;
                    markPendingPlay();
                    promoteForeground();
                    action(PLAY);
                }
                public void onPause() { onPauseCommand(); }
                public void onStop() { onPauseCommand(); }
                public void onSkipToNext() { action(NEXT); }
                public void onSkipToPrevious() { action(PREV); }
                public void onSeekTo(long pos) { seek(pos); }
                public void onCustomAction(String a, Bundle extras) { action("like".equals(a) ? LIKE : DISLIKE); }
            });
            Intent open = ctx.getPackageManager().getLaunchIntentForPackage(ctx.getPackageName());
            session.setSessionActivity(PendingIntent.getActivity(ctx, 0, open, PendingIntent.FLAG_IMMUTABLE));
            session.setActive(true);
        }
        Bitmap art = cover == null ? null : BitmapFactory.decodeByteArray(cover, 0, cover.length);
        MediaMetadata.Builder meta = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, title)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, artist)
                .putLong(MediaMetadata.METADATA_KEY_DURATION, duration);
        if (art != null) {
            meta.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, art);
        }
        session.setMetadata(meta.build());
        session.setPlaybackState(new PlaybackState.Builder()
                .setActions(PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE | PlaybackState.ACTION_PLAY_PAUSE
                        | PlaybackState.ACTION_SKIP_TO_NEXT | PlaybackState.ACTION_SKIP_TO_PREVIOUS
                        | PlaybackState.ACTION_SEEK_TO | PlaybackState.ACTION_STOP)
                .setState(isPlaying ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED, position,
                        isPlaying ? 1f : 0f, SystemClock.elapsedRealtime())
                .addCustomAction(new PlaybackState.CustomAction.Builder("dislike", "Не нравится",
                        R.drawable.ic_dislike).build())
                .addCustomAction(new PlaybackState.CustomAction.Builder("like", liked ? "Убрать из «Мне нравится»" : "Нравится",
                        liked ? R.drawable.ic_liked : R.drawable.ic_like).build())
                .build());

        NotificationManager nm = ctx.getSystemService(NotificationManager.class);
        ensureChannel(nm);
        // До Android 13 кнопки берутся из уведомления, а не из сессии.
        Notification.Builder b = new Notification.Builder(ctx, CHANNEL)
                .setSmallIcon(R.drawable.ic_star)
                .setContentTitle(title)
                .setContentText(artist)
                .setLargeIcon(art)
                .setContentIntent(session.getController().getSessionActivity())
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setShowWhen(false)
                .setOngoing(isPlaying)
                .addAction(button(ctx, R.drawable.ic_prev, "Предыдущий", PREV))
                .addAction(isPlaying ? button(ctx, R.drawable.ic_pause, "Пауза", PAUSE)
                        : button(ctx, R.drawable.ic_play, "Слушать", PLAY))
                .addAction(button(ctx, R.drawable.ic_next, "Следующий", NEXT))
                .addAction(button(ctx, liked ? R.drawable.ic_liked : R.drawable.ic_like, "Нравится", LIKE))
                .setStyle(new Notification.MediaStyle()
                        .setMediaSession(session.getSessionToken())
                        .setShowActionsInCompactView(0, 1, 2));
        notification = b.build();

        if (isPlaying) {
            cancelPendingPlay();
        }
        boolean keepForeground = isPlaying || resumeOnGain || pendingPlay;
        if (keepForeground) {
            if (running == null) {
                startServiceSafe(ctx, nm);
            } else if (inForeground) {
                notifySafe(nm, notification);
            } else {
                running.startInForeground(nm);
            }
        } else {
            detachForeground();
            notifySafe(nm, notification);
        }
        setPlaying(isPlaying);
    }

    private static void ensureChannel(NotificationManager nm) {
        if (nm != null && nm.getNotificationChannel(CHANNEL) == null) {
            NotificationChannel ch = new NotificationChannel(CHANNEL, "Плеер", NotificationManager.IMPORTANCE_LOW);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
        }
    }

    private static void notifySafe(NotificationManager nm, Notification n) {
        if (nm != null && n != null) {
            nm.notify(ID, n);
        }
    }

    private static Notification.Action button(Context ctx, int icon, String title, int code) {
        Intent i = new Intent(ctx, MediaService.class).setAction(String.valueOf(code));
        PendingIntent pi = PendingIntent.getForegroundService(ctx, code, i, PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(android.graphics.drawable.Icon.createWithResource(ctx, icon), title, pi).build();
    }

    private static void onPauseCommand() {
        resumeOnGain = false;
        cancelPendingPlay();
        action(PAUSE);
        if (!playing) {
            abandonFocus();
            detachForeground();
        }
    }

    private static void abandonFocus() {
        if (focus != null && app != null) {
            AudioManager am = app.getSystemService(AudioManager.class);
            if (am != null) {
                am.abandonAudioFocusRequest(focus);
            }
        }
    }

    private static void unregisterNoisy() {
        if (noisy != null && app != null) {
            try {
                app.unregisterReceiver(noisy);
            } catch (IllegalArgumentException ignored) {
            }
            noisy = null;
        }
    }

    /** Фокус звука и «шумный» выход: звонок ставит паузу, выдернутые наушники тоже. */
    private static void setPlaying(boolean now) {
        if (now == playing || app == null) {
            return;
        }
        playing = now;
        AudioManager am = app.getSystemService(AudioManager.class);
        if (now) {
            resumeOnGain = false;
            if (focus == null) {
                focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                .build())
                        .setWillPauseWhenDucked(false)
                        .setOnAudioFocusChangeListener(new AudioManager.OnAudioFocusChangeListener() {
                            public void onAudioFocusChange(int change) {
                                if (change == AudioManager.AUDIOFOCUS_LOSS) {
                                    onPauseCommand();
                                } else if (change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
                                    resumeOnGain = playing || pendingPlay || resumeOnGain;
                                    cancelPendingPlay();
                                    action(PAUSE);
                                } else if (change == AudioManager.AUDIOFOCUS_GAIN && resumeOnGain) {
                                    resumeOnGain = false;
                                    markPendingPlay();
                                    promoteForeground();
                                    action(PLAY);
                                }
                            }
                        }, main)
                        .build();
            }
            if (am != null) {
                am.requestAudioFocus(focus);
            }
            if (noisy == null) {
                noisy = new BroadcastReceiver() {
                    public void onReceive(Context c, Intent i) { onPauseCommand(); }
                };
                IntentFilter filter = new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY);
                if (Build.VERSION.SDK_INT >= 33) {
                    app.registerReceiver(noisy, filter, Context.RECEIVER_NOT_EXPORTED);
                } else {
                    app.registerReceiver(noisy, filter);
                }
            }
        } else if (!resumeOnGain && !pendingPlay) {
            abandonFocus();
        }
        if (!now) {
            unregisterNoisy();
        }
    }

    private static void promoteForeground() {
        if (app == null) {
            return;
        }
        NotificationManager nm = app.getSystemService(NotificationManager.class);
        if (running == null) {
            startServiceSafe(app, nm);
        } else if (!inForeground) {
            running.startInForeground(nm);
        }
    }

    private static void startServiceSafe(Context ctx, NotificationManager nm) {
        try {
            ctx.startForegroundService(new Intent(ctx, MediaService.class));
        } catch (IllegalStateException | SecurityException e) {
            notifySafe(nm, notification);
        }
    }

    private static void detachForeground() {
        if (running != null && inForeground) {
            running.stopForeground(STOP_FOREGROUND_DETACH);
            inForeground = false;
        }
    }

    private static Notification fallbackNotification(Context ctx, NotificationManager nm) {
        ensureChannel(nm);
        return new Notification.Builder(ctx, CHANNEL)
                .setSmallIcon(R.drawable.ic_star)
                .setContentTitle("Яндекс Музыка")
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setShowWhen(false)
                .build();
    }

    private static int parseAction(Intent intent) {
        String a = intent == null ? null : intent.getAction();
        if (a == null) {
            return -1;
        }
        try {
            return Integer.parseInt(a);
        } catch (NumberFormatException e) {
            return -1;
        }
    }

    private void startInForeground(NotificationManager nm) {
        Notification n = notification != null ? notification : fallbackNotification(this, nm);
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            } else {
                startForeground(ID, n);
            }
            inForeground = true;
        } catch (IllegalStateException | SecurityException e) {
            inForeground = false;
            notifySafe(nm, n);
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        running = this;
        if (app == null) {
            app = getApplicationContext();
        }
        int code = parseAction(intent);
        if (code == PLAY) {
            resumeOnGain = false;
            markPendingPlay();
        } else if (code == PAUSE) {
            resumeOnGain = false;
            cancelPendingPlay();
        }
        NotificationManager nm = getSystemService(NotificationManager.class);
        // Система ждёт startForeground в ответ на startForegroundService, даже если это пауза.
        if (!inForeground) {
            startInForeground(nm);
        }
        if (!(playing || resumeOnGain || pendingPlay)) {
            detachForeground();
            if (code == PAUSE) {
                abandonFocus();
            }
        }
        if (code >= 0) {
            action(code);
        }
        return START_NOT_STICKY;
    }

    // Окно Slint поднимается раз на процесс, поэтому смахнутое приложение закрываем целиком.
    @Override
    public void onTaskRemoved(Intent root) {
        android.os.Process.killProcess(android.os.Process.myPid());
    }

    @Override
    public void onDestroy() {
        running = null;
        inForeground = false;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
