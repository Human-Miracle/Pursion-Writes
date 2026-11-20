//! The real [`TranscriptSource`]: `SFSpeechRecognizer` fed by an
//! `AVAudioEngine` input tap, plus the permission and locale helpers.
//!
//! Threads: the tap block runs on an AVFoundation audio thread and only
//! appends the buffer to the current request (behind a mutex; it creates
//! no AppKit objects). Recognition results arrive on a private serial
//! operation queue, are reduced to plain `String`s there and handed to the
//! main queue through [`deliver`]. Permission replies arrive on arbitrary
//! threads; the controller hops them to the main queue.
//!
//! Ownership: the engine holds the tap block, the block holds an `Arc` of
//! the [`Feed`] (the current request); nothing holds the source or the
//! controller, so there is no cycle. `cancel` (also run on drop) removes
//! the tap, stops the engine and cancels every task.

use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObjectProtocol, ProtocolObject};
use objc2::AnyThread;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_avf_audio::{
    AVAudioEngine, AVAudioEngineConfigurationChangeNotification, AVAudioPCMBuffer, AVAudioTime,
};
use objc2_foundation::{
    NSBundle, NSError, NSLocale, NSNotification, NSNotificationCenter, NSOperationQueue, NSString,
};
use objc2_speech::{
    SFSpeechAudioBufferRecognitionRequest, SFSpeechRecognitionResult, SFSpeechRecognitionTask,
    SFSpeechRecognitionTaskHint, SFSpeechRecognizer, SFSpeechRecognizerAuthorizationStatus,
};

use super::{deliver, SourceEvent, TranscriptSource};

/// Frames per tap buffer (about 20 ms at 48 kHz).
const TAP_BUFFER_FRAMES: u32 = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Granted,
    Undetermined,
    Denied,
}

/// Both usage descriptions are in the running bundle's Info.plist (asking
/// for permission without them crashes the process).
pub fn usage_descriptions_present() -> bool {
    let bundle = NSBundle::mainBundle();
    [
        "NSMicrophoneUsageDescription",
        "NSSpeechRecognitionUsageDescription",
    ]
    .iter()
    .all(|key| {
        bundle
            .objectForInfoDictionaryKey(&NSString::from_str(key))
            .is_some()
    })
}

pub fn speech_permission() -> Permission {
    // SAFETY: a class method without arguments.
    let status = unsafe { SFSpeechRecognizer::authorizationStatus() };
    match status {
        SFSpeechRecognizerAuthorizationStatus::Authorized => Permission::Granted,
        SFSpeechRecognizerAuthorizationStatus::NotDetermined => Permission::Undetermined,
        _ => Permission::Denied,
    }
}

/// Shows the system prompt; `done` runs on an arbitrary thread.
pub fn request_speech_permission(done: impl Fn() + Send + Sync + 'static) {
    let block = RcBlock::new(move |_status: SFSpeechRecognizerAuthorizationStatus| done());
    // SAFETY: the usage description is present (checked before); the
    // handler only hops to the main queue, so any thread is fine.
    unsafe { SFSpeechRecognizer::requestAuthorization(&block) };
}

pub fn microphone_permission() -> Permission {
    // SAFETY: an AVFoundation-exported constant.
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
        return Permission::Denied;
    };
    // SAFETY: a class method with a valid media type.
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) };
    match status {
        AVAuthorizationStatus::Authorized => Permission::Granted,
        AVAuthorizationStatus::NotDetermined => Permission::Undetermined,
        _ => Permission::Denied,
    }
}

/// Shows the system prompt; `done` runs on an arbitrary thread.
pub fn request_microphone_permission(done: impl Fn() + Send + Sync + 'static) {
    // SAFETY: an AVFoundation-exported constant.
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
        done();
        return;
    };
    let block = RcBlock::new(move |_granted: Bool| done());
    // SAFETY: valid media type; the usage description is present; the
    // handler only hops to the main queue.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &block) };
}

/// Identifiers of the locales speech recognition supports.
pub fn supported_locale_ids() -> Vec<String> {
    // SAFETY: a class method without arguments.
    let set = unsafe { SFSpeechRecognizer::supportedLocales() };
    set.allObjects()
        .iter()
        .map(|l| l.localeIdentifier().to_string())
        .collect()
}

/// A configured `SFSpeechRecognizer`.
pub struct Recognizer {
    inner: Retained<SFSpeechRecognizer>,
}

impl Recognizer {
    /// For `locale` (an identifier), or the system language.
    pub fn new(locale: Option<&str>) -> Result<Self, String> {
        let alloc = SFSpeechRecognizer::alloc();
        // SAFETY: designated initialisers; both return nil for an
        // unsupported language, which is handled.
        let inner = unsafe {
            match locale {
                Some(id) => SFSpeechRecognizer::initWithLocale(
                    alloc,
                    &NSLocale::localeWithLocaleIdentifier(&NSString::from_str(id)),
                ),
                None => SFSpeechRecognizer::init(alloc),
            }
        };
        let Some(inner) = inner else {
            return Err(
                "Speech recognition doesn’t support this language. Choose another \
                        one in Edit › Dictation Language."
                    .to_owned(),
            );
        };
        // SAFETY: plain getter.
        if !unsafe { inner.isAvailable() } {
            return Err(
                "Speech recognition isn’t available right now. Try again in a moment.".to_owned(),
            );
        }
        // Results on a private serial queue (not the main queue): the
        // handler only extracts strings and hops to main itself.
        let queue = NSOperationQueue::new();
        queue.setMaxConcurrentOperationCount(1);
        queue.setName(Some(&NSString::from_str("com.pursion.writes.dictation")));
        // SAFETY: our handlers are fine on any serial queue.
        unsafe { inner.setQueue(&queue) };
        Ok(Self { inner })
    }

    pub fn supports_on_device(&self) -> bool {
        // SAFETY: plain getter.
        unsafe { self.inner.supportsOnDeviceRecognition() }
    }

    pub fn locale_id(&self) -> String {
        // SAFETY: plain getter.
        unsafe { self.inner.locale() }
            .localeIdentifier()
            .to_string()
    }

    /// Filler removal and spoken Markdown are English-only.
    pub fn is_english(&self) -> bool {
        let id = self.locale_id();
        id == "en" || id.starts_with("en_") || id.starts_with("en-")
    }

    /// The language's name in the user's language, e.g. "Welsh".
    pub fn language_name(&self) -> String {
        NSLocale::currentLocale()
            .localizedStringForLocaleIdentifier(&NSString::from_str(&self.locale_id()))
            .to_string()
    }
}

/// A request the tap may append to from its audio thread.
struct SendRequest(Retained<SFSpeechAudioBufferRecognitionRequest>);

// SAFETY: `SFSpeechAudioBufferRecognitionRequest` is documented for use
// from the audio tap (Apple's samples append from the tap block); the tap
// only calls `appendAudioPCMBuffer:` on it, and everything else (creation,
// configuration, `endAudio`) happens on the main thread. Retain/release
// are thread-safe.
unsafe impl Send for SendRequest {}

/// The request currently receiving audio, shared with the tap block.
#[derive(Default)]
struct Feed {
    request: Mutex<Option<SendRequest>>,
}

impl Feed {
    fn set(&self, request: Option<Retained<SFSpeechAudioBufferRecognitionRequest>>) {
        if let Ok(mut current) = self.request.lock() {
            *current = request.map(SendRequest);
        }
    }
}

/// One recognition task and its request.
struct Task {
    id: u64,
    request: Retained<SFSpeechAudioBufferRecognitionRequest>,
    task: Retained<SFSpeechRecognitionTask>,
}

pub struct SpeechSource {
    recognizer: Recognizer,
    on_device: bool,
    session: u64,
    next_id: u64,
    engine: Option<Retained<AVAudioEngine>>,
    feed: Arc<Feed>,
    current: Option<Task>,
    /// Ended (rotated or stopped) tasks waiting for their final result.
    ending: Vec<Task>,
    stopping: bool,
    /// Configuration-change observer token.
    observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

impl SpeechSource {
    pub fn new(recognizer: Recognizer, on_device: bool) -> Self {
        Self {
            recognizer,
            on_device,
            session: 0,
            next_id: 0,
            engine: None,
            feed: Arc::new(Feed::default()),
            current: None,
            ending: Vec::new(),
            stopping: false,
            observer: None,
        }
    }

    /// Installs the tap on the input node (in its current format).
    fn install_tap(&self, engine: &AVAudioEngine) -> Result<(), String> {
        // SAFETY: plain getters on the main thread.
        let input = unsafe { engine.inputNode() };
        // SAFETY: bus 0 exists on the input node.
        let format = unsafe { input.outputFormatForBus(0) };
        // SAFETY: plain getters.
        if unsafe { format.sampleRate() } <= 0.0 || unsafe { format.channelCount() } == 0 {
            return Err("No microphone is available.".to_owned());
        }
        let feed = Arc::clone(&self.feed);
        let block = RcBlock::new(
            move |buffer: NonNull<AVAudioPCMBuffer>, _when: NonNull<AVAudioTime>| {
                // Audio thread: no AppKit, no allocation beyond the append.
                if let Ok(request) = feed.request.lock() {
                    if let Some(request) = request.as_ref() {
                        // SAFETY: AVFoundation passes a valid buffer for the
                        // duration of the call; see `SendRequest`.
                        unsafe { request.0.appendAudioPCMBuffer(buffer.as_ref()) };
                    }
                }
            },
        );
        // SAFETY: bus 0 with the node's own output format; the engine copies
        // (retains) the block until `removeTapOnBus:`.
        unsafe {
            input.installTapOnBus_bufferSize_format_block(
                0,
                TAP_BUFFER_FRAMES,
                Some(&format),
                RcBlock::as_ptr(&block),
            );
        }
        Ok(())
    }

    fn start_engine(&self, engine: &AVAudioEngine) -> Result<(), String> {
        self.install_tap(engine)?;
        // SAFETY: plain calls on the main thread.
        unsafe { engine.prepare() };
        // SAFETY: as above.
        unsafe { engine.startAndReturnError() }.map_err(|e| {
            // SAFETY: as above.
            unsafe { engine.inputNode().removeTapOnBus(0) };
            format!(
                "The microphone couldn’t start: {}",
                e.localizedDescription()
            )
        })
    }

    fn stop_engine(&mut self) {
        if let Some(engine) = &self.engine {
            // SAFETY: plain calls on the main thread; removing a tap that is
            // not installed is harmless.
            unsafe {
                engine.inputNode().removeTapOnBus(0);
                engine.stop();
            }
        }
        self.feed.set(None);
    }

    /// Starts a new task and points the tap at its request *before* the
    /// caller ends the old one, so each buffer reaches exactly one request.
    fn begin_segment(&mut self) {
        self.next_id += 1;
        let id = self.next_id;
        let session = self.session;
        // SAFETY: plain constructor and setters on the main thread.
        let request = unsafe { SFSpeechAudioBufferRecognitionRequest::new() };
        // SAFETY: plain setters (addsPunctuation is macOS 13+, our minimum).
        unsafe {
            request.setShouldReportPartialResults(true);
            request.setRequiresOnDeviceRecognition(self.on_device);
            request.setAddsPunctuation(true);
            request.setTaskHint(SFSpeechRecognitionTaskHint::Dictation);
        }
        deliver(session, SourceEvent::Began(id));
        let handler = RcBlock::new(
            move |result: *mut SFSpeechRecognitionResult, error: *mut NSError| {
                // Recognizer queue: reduce to strings, hop to main.
                // SAFETY: Speech passes a valid result or null.
                if let Some(result) = unsafe { result.as_ref() } {
                    // SAFETY: plain getters on a valid result.
                    let text = unsafe { result.bestTranscription().formattedString() }.to_string();
                    // SAFETY: as above.
                    if unsafe { result.isFinal() } {
                        deliver(session, SourceEvent::Final(id, text));
                        return;
                    }
                    deliver(session, SourceEvent::Partial(id, text));
                }
                // SAFETY: Speech passes a valid error or null.
                if let Some(error) = unsafe { error.as_ref() } {
                    let error = Some(error.localizedDescription().to_string());
                    deliver(session, SourceEvent::Ended { segment: id, error });
                }
            },
        );
        // SAFETY: a configured request; the recognizer copies the handler.
        let task = unsafe {
            self.recognizer
                .inner
                .recognitionTaskWithRequest_resultHandler(&request, &handler)
        };
        self.feed.set(Some(request.clone()));
        self.current = Some(Task { id, request, task });
    }
}

impl TranscriptSource for SpeechSource {
    fn start(&mut self, session: u64) -> Result<(), String> {
        self.session = session;
        self.stopping = false;
        // SAFETY: plain constructor on the main thread.
        let engine = unsafe { AVAudioEngine::new() };
        self.begin_segment();
        if let Err(why) = self.start_engine(&engine) {
            self.cancel();
            return Err(why);
        }
        // Headphones plugged in etc.: the engine stops itself and posts
        // this; restart it on the main queue.
        let block = RcBlock::new(|_n: NonNull<NSNotification>| super::audio_changed());
        // SAFETY: AVFAudio-exported name; the main operation queue runs the
        // block on the main thread; the token is removed in `cancel`.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(AVAudioEngineConfigurationChangeNotification),
                Some(&engine),
                Some(&NSOperationQueue::mainQueue()),
                &block,
            )
        };
        self.observer = Some(observer);
        self.engine = Some(engine);
        Ok(())
    }

    fn rotate(&mut self) {
        if self.stopping {
            return;
        }
        let old = self.current.take();
        self.begin_segment(); // The tap now feeds the new request ...
        if let Some(old) = old {
            // ... so the old one can be ended without losing a buffer.
            // SAFETY: plain call on the main thread.
            unsafe { old.request.endAudio() };
            self.ending.push(old);
        }
    }

    fn segment_ended(&mut self, segment: u64) {
        if let Some(i) = self.ending.iter().position(|t| t.id == segment) {
            let task = self.ending.remove(i);
            // SAFETY: cancelling a finished task is a no-op.
            unsafe { task.task.cancel() };
            return;
        }
        if self.current.as_ref().is_some_and(|t| t.id == segment) {
            // The recognizer ended the current task by itself.
            let old = self.current.take();
            if !self.stopping {
                self.begin_segment();
            }
            if let Some(old) = old {
                // SAFETY: as above.
                unsafe { old.task.cancel() };
            }
        }
    }

    fn stop(&mut self) {
        self.stopping = true;
        self.stop_engine();
        if let Some(old) = self.current.take() {
            // The final result for what was heard follows.
            // SAFETY: plain call on the main thread.
            unsafe { old.request.endAudio() };
            self.ending.push(old);
        }
    }

    fn cancel(&mut self) {
        self.stopping = true;
        self.stop_engine();
        if let Some(observer) = self.observer.take() {
            // SAFETY: the token came from `addObserverForName…`.
            unsafe { NSNotificationCenter::defaultCenter().removeObserver(observer.as_ref()) };
        }
        for task in self.current.take().into_iter().chain(self.ending.drain(..)) {
            // SAFETY: plain call on the main thread.
            unsafe { task.task.cancel() };
        }
        self.engine = None;
    }

    fn audio_changed(&mut self) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        eprintln!("dictation: audio configuration changed; restarting the microphone");
        // SAFETY: plain calls on the main thread.
        unsafe {
            engine.inputNode().removeTapOnBus(0);
            engine.stop();
        }
        if let Err(why) = self.start_engine(&engine) {
            deliver(self.session, SourceEvent::Failed(why));
        }
    }
}

impl Drop for SpeechSource {
    fn drop(&mut self) {
        self.cancel();
    }
}
