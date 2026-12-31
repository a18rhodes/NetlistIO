# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""
The Compiler orchestration engine.

Replaces the legacy 'Flattener'. The Compiler treats the netlist as a
graph of translation units. It iteratively parses files and library sections,
resolving paths and queueing new work until the entire graph is built.
"""

import logging
from collections import deque
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

from netlistio.ingestor.library import LibraryProcessor
from netlistio.ingestor.parser import Parser
from netlistio.ingestor.scanner import Scanner
from netlistio.models.parsing import (
    WHOLE_FILE,
    IncludeDirective,
    LibraryDirective,
    ParseRegion,
    ParseResult,
    RegionType,
)

__all__ = ["Compiler"]

_LOGGER = logging.getLogger(__name__)


@dataclass(slots=True, frozen=True)
class _CompilerQueueKey:
    filepath: str
    start_byte: int
    end_byte: int


class Compiler:
    """
    Orchestrates the parsing of a full netlist hierarchy.

    Manages the parsing queue, path resolution, and library section extraction.
    """

    def __init__(
        self,
        root_filepath: Path,
        parser_factory: Callable[[Path, Scanner], Parser],
        scanner_factory: Callable[[Path], Scanner],
        library_factory: Callable[[], LibraryProcessor],
        num_workers: int = 4,
    ):
        """
        Initialize the compiler.

        :param root_filepath: Entry point of the netlist.
        :param parser_factory: Callable to create new Parsers.
        :param scanner_factory: Callable to create new Scanners.
        :param library_factory: Callable to create a LibraryProcessor.
        :param num_workers: Worker count passed to each file parse.
        """
        self._root = Path(root_filepath).resolve()
        self._parser_factory = parser_factory
        self._scanner_factory = scanner_factory
        self._library_processor = library_factory()
        self._num_workers = num_workers
        self._visited_regions: set[_CompilerQueueKey] = set()
        self._queue: deque[ParseRegion] = deque()
        self._aggregated_result = ParseResult(filepath=str(self._root))

    @property
    def visited_regions(self) -> frozenset:
        """Returns an immutable snapshot of visited region keys (deduplication guard)."""
        return frozenset(self._visited_regions)

    def compile(self) -> ParseResult:
        """
        Execute the compilation process.

        Resets internal state so the compiler may be reused for repeated runs.

        :return: Aggregated ParseResult from all discovered files and regions.
        """
        self._visited_regions.clear()
        self._queue.clear()
        self._aggregated_result = ParseResult(filepath=str(self._root))
        root_region = self._create_file_region(self._root)
        self._enqueue(root_region)
        while self._queue:
            region = self._queue.popleft()
            result = self._parse_region(region)
            self._aggregated_result.cells.extend(result.cells)
            self._aggregated_result.errors.extend(result.errors)
            for directive in result.includes:
                self._handle_directive(directive, region.filepath)
        return self._aggregated_result

    def _enqueue(self, region: ParseRegion):
        """Add region to queue if not already visited."""
        key = _CompilerQueueKey(str(region.filepath), region.start_byte, region.end_byte)
        if key not in self._visited_regions:
            self._visited_regions.add(key)
            self._queue.append(region)

    def _parse_region(self, region: ParseRegion) -> ParseResult:
        """
        Parses a specific region of a file.

        Handles both full files (scanning for macros first) and strict
        byte-ranges (library sections, treated as flat lists of models).
        """
        path = Path(region.filepath)
        if region.start_byte == 0 and region.end_byte == WHOLE_FILE:
            return self._parse_whole_file(path=path)
        # LIB sections are treated as flat lists of models/subckts without further nesting.
        return self._parse_slice(path=path, region=region)

    def _parse_whole_file(self, path: Path):
        scanner = self._scanner_factory(path)
        regions = scanner.scan()
        parser = self._parser_factory(path, regions)
        return parser.parse(num_workers=self._num_workers)

    def _parse_slice(self, path: Path, region: ParseRegion):
        parser = self._parser_factory(path, [region])
        return parser.parse(num_workers=self._num_workers)

    def _handle_directive(self, directive: IncludeDirective, context_filepath: str):
        """Resolves path and adds new work to queue."""
        try:
            path = self._resolve_path(directive.filepath, Path(context_filepath).parent)
        except FileNotFoundError:
            if directive.strict:
                _LOGGER.warning("Could not resolve include '%s' in %s", directive.filepath, context_filepath)
            return
        if isinstance(directive, LibraryDirective) and directive.section:
            try:
                region = self._create_section_region(path=path, section=directive.section)
                self._enqueue(region)
            except ValueError:
                _LOGGER.warning("Section '%s' not found in %s", directive.section, directive.filepath)
        else:
            region = self._create_file_region(path)
            self._enqueue(region)

    def _create_section_region(self, path: Path, section: str):
        section_info = self._library_processor.find_section(path, section)
        return ParseRegion(
            filepath=str(path),
            start_byte=section_info.start_byte,
            end_byte=section_info.end_byte,
            region_type=RegionType.GLOBAL,
        )

    def _create_file_region(self, path: Path) -> ParseRegion:
        """Create a region representing an entire file."""
        return ParseRegion(filepath=str(path), start_byte=0, end_byte=WHOLE_FILE, region_type=RegionType.GLOBAL)

    def _resolve_path(self, filename: str, base_dir: Path) -> Path:
        """Resolve absolute path from filename relative to base or root."""
        p = Path(filename)
        if p.is_absolute() and p.exists():
            return p.resolve()
        for candidate_root in (base_dir, self._root.parent):
            candidate = candidate_root / filename
            if candidate.exists():
                return candidate.resolve()
        raise FileNotFoundError(filename)
