import JavaScriptCore
import XCTest

/// 录音网页里的脚本：配上假的麦克风接口，按不同的先后停止、重新开始，麦克风都要关得掉
final class VoiceCapturePageTests: XCTestCase {
    private static let fakes = """
    var window = globalThis;
    var posted = [], tracks = [], requests = [], contexts = [], processors = [], suspended = false;
    window.webkit = { messageHandlers: { voice: { postMessage: (m) => posted.push(m) } } };
    var document = { addEventListener: () => {}, visibilityState: 'visible' };
    var btoa = () => 'AAAA';
    function makeStream() {
      const track = { live: true, enabled: true, stop() { this.live = false; }, getSettings: () => ({}) };
      tracks.push(track);
      return { getTracks: () => [track], getAudioTracks: () => [track] };
    }
    var navigator = { mediaDevices: { getUserMedia: () => new Promise((resolve, reject) => {
      requests.push({ grant: () => resolve(makeStream()), refuse: () => reject({ name: 'NotAllowedError', message: '' }) });
    }) } };
    window.AudioContext = class {
      constructor() { this.state = suspended ? 'suspended' : 'running'; this.sampleRate = 48000; contexts.push(this); }
      resume() { return new Promise((resolve) => { this.finishResume = () => { this.state = 'running'; resolve(); }; }); }
      close() { this.state = 'closed'; return Promise.resolve(); }
      createMediaStreamSource() { return { connect() {}, disconnect() {} }; }
      createScriptProcessor() {
        const p = { connected: false, connect() { this.connected = true; }, disconnect() { this.connected = false; } };
        processors.push(p);
        return p;
      }
    };
    function speak() {
      processors.filter((p) => p.connected && p.onaudioprocess)
        .forEach((p) => p.onaudioprocess({ inputBuffer: { getChannelData: () => new Float32Array(4) } }));
    }
    """
    private var page: JSContext!

    override func setUpWithError() throws {
        page = JSContext()
        page.exceptionHandler = { _, error in XCTFail(error?.toString() ?? "") }
        run(Self.fakes)
        let html = VoiceCapturePage.html
        let start = try XCTUnwrap(html.range(of: "<script>")?.upperBound)
        let end = try XCTUnwrap(html.range(of: "</script>")?.lowerBound)
        run(String(html[start..<end]))
        XCTAssertEqual(count("ready"), 1)
    }

    /// 每一步单独执行：执行完才轮到等着的 Promise
    private func run(_ script: String) { page.evaluateScript(script) }
    private func number(_ script: String) -> Int { Int(page.evaluateScript(script).toInt32()) }
    private func count(_ type: String) -> Int { number("posted.filter((m) => m.t === '\(type)').length") }
    private var liveTracks: Int { number("tracks.filter((t) => t.live).length") }

    func testStartThenStop() {
        run("__aipyStart()")
        run("requests[0].grant()")
        XCTAssertEqual(count("started"), 1)
        run("speak()")
        XCTAssertEqual(count("pcm"), 1)
        run("__aipyStop()")
        run("speak()")
        XCTAssertEqual(count("pcm"), 1)
        XCTAssertEqual(liveTracks, 0)
    }

    /// 点了麦克风，系统还没交出来就取消
    func testStopBeforeTheMicrophoneIsGranted() {
        run("__aipyStart()")
        run("__aipyStop()")
        run("requests[0].grant()")
        XCTAssertEqual(liveTracks, 0)
        XCTAssertEqual(count("started"), 0)
        XCTAssertEqual(number("contexts.length"), 0)
    }

    /// 取消以后马上又点：两次请求不管哪个先回来，都只剩后一次的那条流，声音只发一份
    func testRestartBeforeTheFirstRequestReturns() {
        for order in [[0, 1], [1, 0]] {
            run("posted = []; tracks = []; requests = []; processors = []; contexts = []")
            run("__aipyStart()")
            run("__aipyStop()")
            run("__aipyStart()")
            for index in order { run("requests[\(index)].grant()") }
            XCTAssertEqual(count("started"), 1, "\(order)")
            XCTAssertEqual(liveTracks, 1, "\(order)")
            run("speak()")
            XCTAssertEqual(count("pcm"), 1, "\(order)")
            run("__aipyStop()")
            XCTAssertEqual(liveTracks, 0, "\(order)")
        }
    }

    /// 作废的那次后来失败了，不能当成现在这次出错
    func testAnOutdatedFailureIsIgnored() {
        run("__aipyStart()")
        run("__aipyStart()")
        run("requests[1].grant()")
        run("requests[0].refuse()")
        XCTAssertEqual(count("error"), 0)
        XCTAssertEqual(liveTracks, 1)
        run("__aipyStop()")
        run("__aipyStart()")
        run("requests[2].refuse()")
        XCTAssertEqual(count("error"), 1)
    }

    func testStopWhileTheAudioContextResumes() {
        run("suspended = true")
        run("__aipyStart()")
        run("requests[0].grant()")
        XCTAssertEqual(count("started"), 0)
        run("__aipyStop()")
        run("contexts[0].finishResume()")
        XCTAssertEqual(count("started"), 0)
        XCTAssertEqual(liveTracks, 0)
        XCTAssertEqual(number("processors.length"), 0)
    }

    func testMicrophoneTakenAwayIsReportedOnce() {
        run("__aipyStart()")
        run("requests[0].grant()")
        run("tracks[0].onended()")
        run("tracks[0].onended()")
        XCTAssertEqual(count("ended"), 1)
        run("__aipyStart()")
        run("requests[1].grant()")
        run("tracks[0].onended()")
        XCTAssertEqual(count("ended"), 1, "前一次的流不能把这一次停掉")
        XCTAssertEqual(liveTracks, 1)
    }
}
