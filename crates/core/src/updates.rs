//! Ile aktualizacji wypisał `winget upgrade`.

/// Liczy wiersze pierwszej tabeli. Nagłówki są w języku systemu, więc nie patrzy na słowa: tabela zaczyna się kreskami,
/// a każdy jej wiersz kończy się nazwą źródła. Bez tabeli nie ma czego aktualizować.
pub fn count(out: &str) -> usize {
    // Kręcące się kółko postępu kończy się samym `\r`.
    let mut lines = out.split(['\r', '\n']).map(str::trim_end).filter(|l| !l.is_empty());
    if !lines.any(|l| l.len() > 10 && l.bytes().all(|b| b == b'-')) {
        return 0;
    }
    lines.take_while(|l| matches!(l.split_whitespace().next_back(), Some("winget" | "msstore"))).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rows_of_the_first_table() {
        let out = "   - \r   \\ \rName      Id        Version Available Source\r\n-----------------------------------------\r\nGit       Git.Git   2.56.1  2.56.2    winget\r\nSmart App XP8JRF5S  9.0     9.1       msstore\r\n2 upgrades available.\r\n\r\nThe following packages have an upgrade available, but require explicit targeting:\r\nName Id Version Available Source\r\n-----------------------------------------\r\nX    Y  1       2         winget\r\n";
        assert_eq!(count(out), 2);
        assert_eq!(count("Nie znaleziono zainstalowanego pakietu.\r\n"), 0);
        assert_eq!(count(""), 0);
    }
}
