import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

import {
  classifyDroppedFilePath,
  classifyDroppedFiles,
  deriveDropMediaTitle,
  extractFileExtension,
  extractFileName,
  localPathToFileUrl,
  resolveDropZone,
} from '../src/lib/dragDrop.ts';

describe('dragDrop helpers', () => {
  it('classifies subtitle, media, and unknown file extensions case-insensitively', () => {
    assert.equal(extractFileName('C:\\Videos\\Show\\Ep.01.MKV'), 'Ep.01.MKV');
    assert.equal(extractFileExtension('/home/user/movie.pt-BR.SRT'), 'srt');
    assert.equal(extractFileExtension('/home/user/noext'), '');

    assert.equal(classifyDroppedFilePath('C:\\subs\\movie.srt'), 'subtitle');
    assert.equal(classifyDroppedFilePath('/tmp/anime.ASS'), 'subtitle');
    assert.equal(classifyDroppedFilePath('/tmp/anime.ssa'), 'subtitle');
    assert.equal(classifyDroppedFilePath('/tmp/web.vtt'), 'subtitle');

    assert.equal(classifyDroppedFilePath('D:\\Movies\\dune.mkv'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/clip.mp4'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/playlist.m3u8'), 'media');
    assert.equal(classifyDroppedFilePath('D:\\Rip\\VIDEO_TS.vob'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/old.divx'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/clip.3g2'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/clip.asf'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/clip.rm'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/clip.rmvb'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/clip.f4v'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/disc.iso'), 'media');
    assert.equal(classifyDroppedFilePath('/home/u/notes.txt'), 'unknown');

    const grouped = classifyDroppedFiles([
      '/videos/ep1.mkv',
      '/subs/ep1.pt-br.srt',
      '/videos/ep2.mp4',
      '/docs/readme.pdf',
      '   ',
    ]);
    assert.deepEqual(grouped.media, ['/videos/ep1.mkv', '/videos/ep2.mp4']);
    assert.deepEqual(grouped.subtitles, ['/subs/ep1.pt-br.srt']);
    assert.deepEqual(grouped.unknown, ['/docs/readme.pdf']);
  });

  it('converts Windows, POSIX, and UNC paths to valid file:// URLs', () => {
    assert.equal(
      localPathToFileUrl('C:\\My Videos\\Episode 01 [1080p].mkv'),
      'file:///C:/My%20Videos/Episode%2001%20%5B1080p%5D.mkv',
    );
    assert.equal(
      localPathToFileUrl('/home/alice/movies/My Movie.mp4'),
      'file:///home/alice/movies/My%20Movie.mp4',
    );
    assert.equal(
      localPathToFileUrl('\\\\nas\\media\\film.mkv'),
      'file://nas/media/film.mkv',
    );
    assert.equal(
      localPathToFileUrl('\\\\?\\C:\\My Videos\\Episode 01 [1080p].mkv'),
      'file:///C:/My%20Videos/Episode%2001%20%5B1080p%5D.mkv',
    );
    assert.equal(
      localPathToFileUrl('//?/D:/Movies/Film.mp4'),
      'file:///D:/Movies/Film.mp4',
    );
    assert.equal(
      localPathToFileUrl('\\\\?\\UNC\\nas\\media\\film.mkv'),
      'file://nas/media/film.mkv',
    );
    assert.equal(
      localPathToFileUrl('file:///already/encoded.mkv'),
      'file:///already/encoded.mkv',
    );
    assert.equal(deriveDropMediaTitle('C:\\Videos\\Blade.Runner.2049.mkv'), 'Blade.Runner.2049');
  });

  it('resolves play vs queue drop zones cleanly for idle and active playback', () => {
    assert.equal(
      resolveDropZone({ mediaIdle: true, hasMediaFiles: true, cursorY: 250, containerHeight: 270 }),
      'play',
    );
    assert.equal(
      resolveDropZone({ mediaIdle: false, hasMediaFiles: false, cursorY: 250, containerHeight: 270 }),
      'play',
    );
    assert.equal(
      resolveDropZone({ mediaIdle: false, hasMediaFiles: true, cursorY: 100, containerHeight: 270 }),
      'play',
    );
    assert.equal(
      resolveDropZone({ mediaIdle: false, hasMediaFiles: true, cursorY: 220, containerHeight: 270 }),
      'queue',
    );
  });
});
