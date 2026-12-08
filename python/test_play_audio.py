import array
import os
import tempfile
import unittest
import wave

from play_audio import Reader, RATE


class PlaybackReaderTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.temp.name, "source.wav")
        with wave.open(self.path, "wb") as f:
            f.setparams((1, 2, RATE, 0, "NONE", ""))
            f.writeframes(array.array("h", [10000]) * (RATE * 2))
        self.reader = Reader()

    def tearDown(self):
        self.reader.close()
        self.temp.cleanup()

    def test_mutes_do_not_shift_or_touch_neighboring_audio(self):
        plan = {"base": self.path, "clips": [], "mutes": [[0.25, 0.5]]}
        audio = array.array("h", self.reader.block(plan, 0, RATE))
        self.assertEqual(len(audio), RATE)
        self.assertEqual(audio[100], 10000)
        self.assertEqual(audio[int(0.4 * RATE)], 0)
        self.assertEqual(audio[int(0.7 * RATE)], 10000)

    def test_sections_seek_relative_to_their_fixed_interval(self):
        plan = {"base": None, "clips": [{"start": 5, "end": 7, "wav": self.path}], "mutes": []}
        audio = array.array("h", self.reader.block(plan, int(5.5 * RATE), 100))
        self.assertEqual(list(audio), [10000] * 100)

    def test_pending_section_never_plays_the_original(self):
        plan = {"base": None, "clips": [{"start": 0, "end": 2, "wav": None}], "mutes": []}
        self.assertIsNone(self.reader.block(plan, 0, 100))

    def test_long_timeline_requires_only_the_requested_block(self):
        plan = {"base": None, "clips": [{"start": 2398, "end": 2400, "wav": self.path}], "mutes": []}
        self.assertEqual(len(self.reader.block(plan, 2399 * RATE, 2205)), 4410)


if __name__ == "__main__":
    unittest.main()
